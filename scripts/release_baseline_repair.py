"""Explicit, reviewed repair of the general baseline in the release workflow."""
import hashlib
import json
from pathlib import Path
import shlex
import subprocess
import time
import uuid

import release_production_tests as production


def remote(config, command, timeout=180):
    arguments = ['gcloud', 'compute', 'ssh', config['instance'], '--project=' + config['project'],
        '--zone=' + config['zone'], '--tunnel-through-iap', '--quiet',
        '--ssh-key-file=' + config['ssh_key_file'], '--command=' + command]
    return subprocess.check_output(arguments, text=True, timeout=timeout)


def protected_state(config):
    production.require(len(config['protected_tenant_ids']) == 1,
                       'Baseline repair requires one explicit protected installation')
    tenant = config['protected_tenant_ids'][0]
    host = config['protected_standalone'][tenant]
    if host.get('report_uri'):
        report = production.protected_report(host)
        production.require(report['tenant_id'] == tenant, 'Protected report tenant differs')
        return {name: report[name] for name in ('tenant_id', 'installation_id', 'instance_id',
            'installed_track', 'manifest_digest', 'descriptor_sha256', 'feature_flags', 'general_release_only')} | {
                'artifacts': report['artifact_digests']}
    directory = str(Path(host['state_file']).parent)
    program = '''import hashlib,json,os,stat
from pathlib import Path
root=Path(DIRECTORY)
def read(name):
 p=root/name
 f=os.open(p,os.O_RDONLY|os.O_NOFOLLOW)
 s=os.fstat(f)
 assert stat.S_ISREG(s.st_mode) and s.st_uid==0 and s.st_mode & 0o022==0 and s.st_size<2097152
 with os.fdopen(f,'rb') as stream: return stream.read()
state=json.loads(read('update-state.json'))
manifest=json.loads(read('current-manifest.json'))
identity=json.loads(read('installation.json'))
try: policy=json.loads(read('update-policy.json'))
except FileNotFoundError: policy={}
print(json.dumps({'installation_id':identity['organization_id'],'installed_track':state.get('applied_track'),
 'entry':state.get('applied_entry'),'descriptor_sha256':hashlib.sha256(read('update-current-envelope.json')).hexdigest(),
 'artifacts':{name:item['sha256'] for name,item in manifest['components'].items()},
 'feature_flags':state.get('applied_entry',{}).get('feature_flags',{}),
 'general_release_only':policy.get('general_release_only',False)}))
'''.replace('DIRECTORY', repr(directory))
    value = json.loads(remote(host, 'sudo python3 -c ' + shlex.quote(program)))
    actual = json.loads(subprocess.check_output(['gcloud', 'compute', 'instances', 'describe', host['instance'],
        '--project=' + host['project'], '--zone=' + host['zone'], '--format=json(id,status)'], text=True))
    production.require(actual['status'] == 'RUNNING', 'Protected installation is not running')
    entry = value.pop('entry')
    production.require(isinstance(entry, dict), 'Protected installed track receipt is missing')
    value.update(tenant_id=tenant, instance_id=actual['id'], manifest_digest=hashlib.sha256(
        json.dumps(entry, sort_keys=True, separators=(',', ':')).encode()).hexdigest())
    return value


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
    return rollout.baseline_proof(record['digest'], signed, key, storage)


def request(host, action, directory, release_id):
    """Use the installed updater's request inbox; never edit installed state."""
    identifier = str(uuid.uuid5(uuid.NAMESPACE_URL, release_id + ':' + json.dumps(action, sort_keys=True)))
    production.write_private(directory / (identifier + '.json'), {'id': identifier, 'action': action})
    program = '''import json,os,stat
path=INBOX
info=os.stat(path,follow_symlinks=False)
assert stat.S_ISDIR(info.st_mode)
payload=PAYLOAD
try:
 fd=os.open(path+'/request.json',os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600)
except FileExistsError:
 with open(path+'/request.json','rb') as f: assert json.load(f)==json.loads(payload),'Another updater request is pending'
else:
 os.fchown(fd,info.st_uid,info.st_gid)
 os.write(fd,payload)
 os.fsync(fd);os.close(fd)
'''.replace('INBOX', repr(host['update_inbox'])).replace('PAYLOAD', repr(json.dumps({'id': identifier, 'action': action}).encode()))
    remote(host, 'sudo python3 -c ' + shlex.quote(program)
           + ' && sudo systemctl start standalone-update.service')
    return identifier


def install_policy_source(record, config, tools):
    """Install the pinned updater's canonical-target and policy support."""
    host = config['protected_standalone'][config['protected_tenant_ids'][0]]
    # Install only reviewed updater policy code, under its own runtime lease.
    # No application binary or service environment is replaced.
    scratch = '/tmp/system-release-policy-' + record['digest'][:20]
    remote(host, 'umask 077; mkdir -p ' + shlex.quote(scratch))
    try:
        for name in ('updates.py', 'control.py'):
            source = tools.parent / 'standalone' / name
            production.require(source.is_file(), 'Pinned standalone policy source is missing')
            subprocess.run(['gcloud', 'compute', 'scp', str(source), host['instance'] + ':' + scratch + '/' + name,
                '--project=' + host['project'], '--zone=' + host['zone'], '--tunnel-through-iap', '--quiet',
                '--ssh-key-file=' + host['ssh_key_file']], check=True, stdout=subprocess.DEVNULL)
        program = '''import fcntl,os,py_compile,shutil,tempfile
from pathlib import Path
root=Path(ROOT)
with open(root/'runtime.lock','a') as lock:
 fcntl.flock(lock,fcntl.LOCK_EX)
 for name in ['updates.py','control.py']:
  source=Path(SCRATCH)/name
  py_compile.compile(str(source),doraise=True)
  dest=Path(LIBRARY)/name
  with tempfile.NamedTemporaryFile(dir=dest.parent,delete=False) as out:
   out.write(source.read_bytes());out.flush();os.fsync(out.fileno());os.chmod(out.name,0o644)
   os.replace(out.name,dest)
'''.replace('ROOT', repr(str(Path(host['state_file']).parent))).replace('SCRATCH', repr(scratch)).replace('LIBRARY', repr(host['updater_library']))
        remote(host, 'sudo python3 -c ' + shlex.quote(program))
    finally:
        remote(host, 'sudo rm -rf -- ' + shlex.quote(scratch))


def restore_protected(record, config, directory, tools):
    """Apply the repaired signed selection with an explicitly empty service plan."""
    host = config['protected_standalone'][config['protected_tenant_ids'][0]]
    observed = protected_state(config)
    entry = record['baseline_repair']['entry']
    target = entry['targets']['standalone-linux-x86_64']
    production.require(observed['descriptor_sha256'] == target['manifest']['sha256']
                       and observed['artifacts'] == {name: entry['components'][name]['artifacts']['standalone-linux-x86_64']['sha256']
                                                     for name in target['components']},
                       'Protected baseline repair would change installed binaries')
    if host.get('report_uri'):
        # The separately authorized installation operator applies its normal
        # checked update. The release principal only observes this collector.
        deadline = time.time() + 600
        while time.time() < deadline:
            observed = protected_state(config)
            if (observed['installed_track'] == 'general-release'
                    and observed['manifest_digest'] == record['baseline_repair']['entry_digest']
                    and observed['general_release_only'] is True):
                return
            time.sleep(10)
        raise RuntimeError('Protected operator has not completed the checked general baseline repair')
    install_policy_source(record, config, tools)
    request(host, {'action': 'track', 'track': 'general-release'}, directory, record['digest'])
    request(host, {'action': 'check'}, directory, record['digest'])
    program = ('import json; x=json.load(open(' + repr(host['state_file']) + ')); '
               'assert x["track"]=="general-release"; s=x["status"]; '
               'assert s["phase"]=="checked",s.get("error"); a=s["available"]; '
               'assert a["services"]==[],"Protected binary change refused"; '
               'print(json.dumps({"action":"install","release_id":a["release_id"],"catalog_sha256":a["catalog_sha256"]}))')
    action = json.loads(remote(host, 'sudo python3 -c ' + shlex.quote(program)))
    request(host, action, directory, record['digest'])
    command = ('set -a; . ' + shlex.quote(host['operator_environment']) + '; set +a; '
               'python3 ' + shlex.quote(host['updater_library'] + '/updates.py')
               + ' configure --general-release-only true')
    remote(host, 'sudo /bin/sh -c ' + shlex.quote(command))


def execute(record, envelope, rollout, storage, key, directory, tools):
    config = production.configuration()
    manager = production.Manager(config)
    repair = record['baseline_repair']
    production.require(repair['status'] != 'awaiting_smoke', 'Baseline configuration smoke is required')
    if repair['status'] not in ('published', 'complete'):
        record = production.run_stage(record, 'general-release', rollout, storage, key, directory, config, manager)
        record = attest(record, 'before', config, directory, rollout, storage, key)
        deadline = time.time() + 85
        while time.time() < deadline:
            record = rollout.observe(record['digest'], storage)
            if record['baseline_repair']['status'] == 'qualified':
                break
            time.sleep(5)
        production.require(record['baseline_repair']['status'] == 'qualified', 'Baseline tenant proof did not qualify')
        rollout.publish(envelope, key, storage, baseline_digest=record['digest'])
        record, _ = rollout.read(storage, rollout.record_uri(record['digest']))
    if record['baseline_repair']['status'] != 'complete':
        restore_protected(record, config, directory, tools)
        record = attest(record, 'after', config, directory, rollout, storage, key)
    return record
