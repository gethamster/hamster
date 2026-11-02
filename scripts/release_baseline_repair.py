"""Explicit, reviewed repair of the general baseline in the release workflow."""
import time

import release_production_tests as production




def protected_state(config):
    production.require(len(config['protected_tenant_ids']) == 1,
                       'Baseline repair requires one explicit protected installation')
    tenant = config['protected_tenant_ids'][0]
    report = production.protected_report(config['protected_standalone'][tenant])
    production.require(report['tenant_id'] == tenant, 'Protected report tenant differs')
    return {name: report[name] for name in ('tenant_id', 'installation_id', 'instance_id',
        'installed_track', 'manifest_digest', 'descriptor_sha256', 'feature_flags', 'general_release_only')} | {
            'artifacts': report['artifact_digests']}


def attest(record, phase, config, directory, rollout, storage, key):
    value = protected_state(config)
    pointer = production.immutable_json(storage, rollout, directory,
        rollout.PREFIX + '/releases/tracks/' + record['digest'] + '/protected', value)
    receipt = dict(schema_version=1, producer=production.PRODUCER,
        workflow_run_id=record['production_test']['workflow_run_id'], release_id=record['digest'],
        baseline_digest=record['baseline_repair']['entry_digest'], phase=phase,
        checked_at=int(time.time()), protected=value, evidence=pointer)
    path = directory / ('protected-' + phase + '-' + str(receipt['checked_at']) + '.json')
    signed = path.with_suffix('.signed.json')
    path.write_bytes(rollout.tracks.encoded(receipt))
    rollout.release.sign(path, key, signed, validator=rollout.track_baseline.validate_proof)
    return production.retry_mutation(rollout, rollout.baseline_proof, record['digest'], signed, key, storage)






def restore_protected(record, config, directory, tools):
    """Observe the separately authorized operator's normal, checked repair."""
    entry = record['baseline_repair']['entry']
    target = entry['targets']['standalone-linux-x86_64']
    expected = {name: entry['components'][name]['artifacts']['standalone-linux-x86_64']['sha256']
                for name in target['components']}
    deadline = time.time() + 600
    while time.time() < deadline:
        observed = protected_state(config)
        production.require(observed['descriptor_sha256'] == target['manifest']['sha256']
                           and observed['artifacts'] == expected,
                           'Protected baseline repair would change installed binaries')
        if (observed['installed_track'] == 'general-release'
                and observed['manifest_digest'] == record['baseline_repair']['entry_digest']
                and observed['general_release_only'] is True):
            return
        time.sleep(10)
    raise RuntimeError('Protected operator has not completed the checked general baseline repair')


def execute(record, envelope, rollout, storage, key, directory, tools):
    if record['status'] == 'failed_cleaned':
        return record
    production.require(record.get('baseline_repair', {}).get('tenant_only') is not True,
                       'Tenant initialization baseline cannot qualify or publish General release')
    config = production.configuration()
    manager = production.Manager(config)
    record = production.retry_mutation(rollout, rollout.observe, record['digest'], storage)
    if record['status'] == 'cleanup_required':
        return production.cleanup(record, rollout, storage, key, directory, config, manager)
    if record['status'] == 'failed_cleaned':
        return record
    repair = record['baseline_repair']
    production.require(repair['status'] != 'awaiting_smoke', 'Baseline configuration smoke is required')
    if repair['status'] not in ('published', 'complete'):
        record = production.run_stage(record, 'general-release', rollout, storage, key, directory, config, manager)
        record = attest(record, 'before', config, directory, rollout, storage, key)
        deadline = time.time() + 85
        while time.time() < deadline:
            record = production.retry_mutation(rollout, rollout.observe, record['digest'], storage)
            if record['baseline_repair']['status'] == 'qualified':
                break
            time.sleep(5)
        production.require(record['baseline_repair']['status'] == 'qualified', 'Baseline tenant proof did not qualify')
        production.retry_mutation(rollout, rollout.publish, envelope, key, storage, baseline_digest=record['digest'])
        record, _ = rollout.read(storage, rollout.record_uri(record['digest']))
    if record['baseline_repair']['status'] != 'complete':
        restore_protected(record, config, directory, tools)
        record = attest(record, 'after', config, directory, rollout, storage, key)
    return record
