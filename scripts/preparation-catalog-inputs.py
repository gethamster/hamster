#!/usr/bin/env python3
"""Freeze preparation worker/controller inputs into an existing managed catalog job.

Reads authenticated build-detail/source-observation exports. Emits configuration
only; the owning Releases service still authorizes all source and artifact inputs.
"""
import argparse
import copy
import hashlib
import json
from pathlib import Path


def configure(project, detail, sre, pins):
    result = copy.deepcopy(project)
    if result['recipe'] not in {'.dagger/native-catalog.json', '.dagger/studio.json'}:
        raise ValueError('Expected an existing managed Studio or native catalog recipe')
    platform = {'darwin/arm64': 'linux/arm64', 'linux/amd64': 'linux/amd64'}.get(result['platform'])
    if platform is None:
        raise ValueError('Unsupported catalog platform')
    build, receipt = detail['build'], detail['result']
    source = build['source']
    outcome = receipt['outcome']
    if (build['state'] != 'succeeded' or outcome['status'] != 'succeeded'
            or source['tenant_id'] != result['source']['tenant_id']
            or source['commit_sha'] != pins['releases']['commit']
            or build['configuration']['platform'] != platform
            or build['configuration'].get('preparation') is not None):
        raise ValueError('Worker requires a successful same-tenant application build at the pinned revision/platform')
    checks = outcome['checks']
    if (len(checks) != len(build['configuration']['required_checks'])
            or {row['name'] for row in checks} != set(build['configuration']['required_checks'])
            or any(row['passed'] is not True for row in checks)):
        raise ValueError('Worker build lacks required check evidence')
    workers = [row for row in outcome['artifacts'] if row['name'] in {'releases', 'LICENSE'}]
    if len(workers) != 2 or {row['name'] for row in workers} != {'releases', 'LICENSE'}:
        raise ValueError('Worker receipt must contain one releases executable and its LICENSE')
    if sre['tenant_id'] != source['tenant_id'] or sre['commit_sha'] != pins['sre']['commit']:
        raise ValueError('Controller requires the pinned same-tenant SRE source observation')
    canonical = json.dumps({'build': build, 'result': receipt}, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()
    result.setdefault('artifact_inputs', {})['preparation-worker'] = {
        'project_id': source['project_id'], 'build_id': build['id'],
        'receipt_sha256': hashlib.sha256(canonical).hexdigest(), 'artifacts': workers,
    }
    result.setdefault('source_inputs', {})['sre'] = sre
    # Candidate qualification binds exact inputs; a later unrelated success must
    # not silently replace the worker or controller selected above.
    result['follow_source_inputs'] = False
    result['follow_artifact_inputs'] = False
    result['revision'] += 1
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--configuration', type=Path, required=True)
    parser.add_argument('--worker-detail', type=Path, required=True)
    parser.add_argument('--sre-revision', type=Path, required=True)
    parser.add_argument('--pins', type=Path, default=Path(__file__).resolve().parent.parent / 'distribution/dependency-preparation/sources.json')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    read = lambda path: json.loads(path.read_text())
    value = configure(read(args.configuration), read(args.worker_detail), read(args.sre_revision), read(args.pins))
    with args.output.open('x') as output:
        output.write(json.dumps(value, indent=2) + '\n')


if __name__ == '__main__':
    main()
