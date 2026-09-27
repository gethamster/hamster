#!/usr/bin/env python3
"""Manually build reviewed Adam source on the private cluster; no GitHub trigger."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import time
import uuid

CONTEXT = 'gke_horde-fleet_us-central1-a_horde-build'
NAMESPACE = 'adam-publisher'
REGISTRY = 'us-central1-docker.pkg.dev/horde-fleet/hamster-system'
RUNNER = 'us-central1-docker.pkg.dev/horde-fleet/horde-build/runner@sha256:6a0a52e80c0d198b3b1314c68975302048b0830c14e42fc91dffb62b457d5a8c'
DIND = 'docker.io/library/docker@sha256:3ef33f2e220b79ed3ef3b99d81746f06f306cd6340e2cb7331d17ae996e74cb6'


def validate_revision(value):
    if not re.fullmatch('[0-9a-f]{40}', value):
        raise ValueError('source revision must be a complete lowercase commit SHA')
    return value


def build_script(cache_only):
    build = '''docker buildx build --progress=plain --platform linux/amd64 \\
 --build-arg SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" \\
 --label "org.opencontainers.image.revision=$SOURCE_REV" \\
 --label org.opencontainers.image.source=https://github.com/gethamster/adam \\
 --file examples/branch-agent/Dockerfile --target "$target"'''
    if cache_only:
        build += ' --output type=cacheonly .'
        preflight = ''
    else:
        build += ' --metadata-file "/source/$target.metadata.json" --output "type=image,name=$ref,push=true" .'
        preflight = '''
for target in branch-agent adam-runs; do
 ref="$REGISTRY/adam-${target#adam-}:git-$SOURCE_REV"
 if docker buildx imagetools inspect "$ref" >/source/tag-check 2>/source/tag-error; then
  echo 'refusing existing immutable tag; reconcile its receipt first' >&2; exit 2
 elif ! grep -Eq 'not found|manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN' /source/tag-error; then
  echo 'cannot establish immutable tag absence' >&2; exit 2
 fi
done
'''
    return '''set -eu
# sharing=locked Cargo mounts live inside persistent BuildKit state; only this
# serialized Job may attach that state. Ordinary ARC runners never mount it.
while ! test -f /source/ready; do sleep 1; done
while ! docker info >/dev/null 2>&1; do sleep 1; done
finish() {
 status=$?
 trap - EXIT
 python3 - "$status" <<'PY'
import glob,json,os,sys
p='/source/receipt.json'
r=json.load(open(p)) if os.path.exists(p) else {'sourceRevision':os.environ['SOURCE_REV'],
 'cacheOnly':os.environ['CACHE_ONLY']=='true','images':{}}
r['exitCode']=int(sys.argv[1])
for p in glob.glob('/source/*.metadata.json'):
 try:
  m=json.load(open(p));r['images'][os.path.basename(p).split('.')[0]]=m['containerimage.digest']
 except (ValueError,KeyError): pass
open('/dev/termination-log','w').write(json.dumps(r))
PY
 rm -rf /source/docker-auth
 docker builder prune --all -f --keep-storage 120GB >/dev/null 2>&1 || true
 exit "$status"
}
trap finish EXIT
docker builder prune --all -f --keep-storage 120GB >/dev/null
python3 - <<'PY'
import shutil
free=shutil.disk_usage('/cache').free
if free < 40 * 2**30: raise SystemExit('cache disk has less than40GiB free; build held')
PY
# GKE metadata issues a short-lived token for this dedicated publisher KSA.
# The token never enters logs, source, receipts, or the operator workspace.
export DOCKER_CONFIG=/source/docker-auth
mkdir -m700 "$DOCKER_CONFIG"
curl -fsS -H 'Metadata-Flavor: Google' \\
 http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token \\
 | python3 -c 'import sys,json;print(json.load(sys.stdin)["access_token"])' \\
 | docker login -u oauth2accesstoken --password-stdin us-central1-docker.pkg.dev >/dev/null
''' + preflight + '''
mkdir /source/src
tar xf /source/source.tar -C /source/src
cd /source/src
started=$(date +%s)
for target in branch-agent adam-runs; do
 ref="$REGISTRY/adam-${target#adam-}:git-$SOURCE_REV"
 ''' + build + '''
done
finished=$(date +%s)
python3 - "$started" "$finished" <<'PY'
import glob,json,os,sys
r={'sourceRevision':os.environ['SOURCE_REV'],'sourceDateEpoch':int(os.environ['SOURCE_DATE_EPOCH']),
 'cacheOnly':os.environ['CACHE_ONLY']=='true','compileSeconds':int(sys.argv[2])-int(sys.argv[1]),'images':{}}
for p in glob.glob('/source/*.metadata.json'):
 m=json.load(open(p));r['images'][os.path.basename(p).split('.')[0]]=m['containerimage.digest']
open('/source/receipt.json','w').write(json.dumps(r))
open('/dev/termination-log','w').write(json.dumps(r))
PY
rm -rf "$DOCKER_CONFIG"
'''


def resources():
    return [
        {'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': NAMESPACE, 'labels': {'pod-security.kubernetes.io/enforce': 'privileged'}}},
        {'apiVersion': 'v1', 'kind': 'ServiceAccount', 'metadata': {'name': 'adam-image-builder', 'namespace': NAMESPACE}, 'automountServiceAccountToken': False},
        {'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': 'adam-build-cache', 'namespace': NAMESPACE},
         'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'standard-rwo', 'resources': {'requests': {'storage': '200Gi'}}}},
    ]


def job(revision, epoch, cache_only, name='adam-image-build-preview'):
    validate_revision(revision)
    mounts = [{'name': 'source', 'mountPath': '/source'}, {'name': 'sock', 'mountPath': '/var/run'}, {'name': 'cache', 'mountPath': '/cache'}]
    return {'apiVersion': 'batch/v1', 'kind': 'Job', 'metadata': {'name': name, 'namespace': NAMESPACE},
        'spec': {'backoffLimit': 0, 'activeDeadlineSeconds': 3600, 'template': {'spec': {
            'restartPolicy': 'Never', 'serviceAccountName': 'adam-image-builder', 'automountServiceAccountToken': False,
            'nodeSelector': {'workload': 'horde-build-x64', 'kubernetes.io/arch': 'amd64'},
            'tolerations': [{'key': 'horde-build', 'operator': 'Equal', 'value': 'x64', 'effect': 'NoSchedule'}],
            'volumes': [{'name': 'cache', 'persistentVolumeClaim': {'claimName': 'adam-build-cache'}},
                        {'name': 'source', 'emptyDir': {'sizeLimit': '2Gi'}}, {'name': 'sock', 'emptyDir': {'sizeLimit': '64Mi'}}],
            'initContainers': [{'name': 'docker', 'image': DIND, 'restartPolicy': 'Always',
                'command': ['dockerd', '--host=unix:///var/run/docker.sock', '--data-root=/cache/docker', '--log-driver=local', '--log-opt=max-size=20m', '--log-opt=max-file=3'],
                'securityContext': {'privileged': True}, 'volumeMounts': mounts,
                'resources': {'requests': {'cpu': '250m', 'memory': '4Gi'}, 'limits': {'memory': '16Gi'}}}],
            'containers': [{'name': 'builder', 'image': RUNNER, 'securityContext': {'runAsUser': 0},
                'command': ['bash', '-c', build_script(cache_only)], 'volumeMounts': mounts,
                'env': [{'name': k, 'value': v} for k, v in {
                    'DOCKER_HOST': 'unix:///var/run/docker.sock', 'SOURCE_REV': revision,
                    'SOURCE_DATE_EPOCH': str(epoch), 'REGISTRY': REGISTRY, 'CACHE_ONLY': str(cache_only).lower()}.items()],
                'resources': {'requests': {'cpu': '7', 'memory': '24Gi', 'ephemeral-storage': '2Gi'}, 'limits': {'memory': '24Gi', 'ephemeral-storage': '4Gi'}}}],
        }}}}


def kube(*args, data=None, check=True):
    return subprocess.run(['kubectl', '--context', CONTEXT, '--namespace', NAMESPACE, *args],
        input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=check)


def source_archive(repo, revision, destination):
    validate_revision(revision)
    subprocess.run(['git', '-C', str(repo), 'cat-file', '-e', revision + '^{commit}'], check=True)
    with open(destination, 'wb') as out:
        subprocess.run(['git', '-C', str(repo), 'archive', revision], stdout=out, check=True)
    with tarfile.open(destination) as archive:
        for item in archive.getmembers():
            parts = Path(item.name).parts
            if item.name.startswith('/') or '..' in parts or item.issym() or item.islnk() or 'node_modules' in parts:
                raise ValueError('source archive contains unsafe or generated local input')
    return int(subprocess.check_output(['git', '-C', str(repo), 'show', '-s', '--format=%ct', revision]))



def builder_running(pod):
    return any(x.get('name') == 'builder' and 'running' in x.get('state', {})
               for x in pod.get('status', {}).get('containerStatuses', []))


def save_diagnostics(name, receipt_path):
    """Retain bounded private status/log evidence before destroying the Job."""
    path = Path(str(receipt_path) + '.diagnostics.json')
    evidence = {'job': name, 'logLimitBytes': 262144, 'containers': {}}
    try:
        jobs = kube('get', 'job', name, '-o', 'json', check=False)
        pods = kube('get', 'pods', '-l', 'job-name=' + name, '-o', 'json', check=False)
        evidence['jobStatus'] = json.loads(jobs.stdout) if jobs.returncode == 0 and jobs.stdout else {'unavailable': True}
        data = json.loads(pods.stdout) if pods.returncode == 0 and pods.stdout else {'items': []}
        evidence['podStatus'] = data
        for pod in data['items']:
            for container in ('builder', 'docker'):
                output = kube('logs', pod['metadata']['name'], '-c', container,
                              '--tail=1000', '--limit-bytes=262144', check=False)
                evidence['containers'][pod['metadata']['name'] + '/' + container] = {
                    'returnCode': output.returncode,
                    'log': output.stdout[-262144:].decode(errors='replace'),
                    'error': output.stderr[-4096:].decode(errors='replace')}
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        evidence['captureError'] = type(error).__name__
    # If persisting diagnostics fails, the caller leaves the Job/lock intact.
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'w') as out:
        json.dump(evidence, out, indent=2)
    os.chmod(path, 0o600)


def run(args):
    owner = uuid.uuid4().hex
    name = 'adam-image-build-' + owner[:12]
    began = time.monotonic()
    lock_owned = False
    job_created = False
    stopped = False
    with tempfile.TemporaryDirectory(prefix='adam-build-source-') as temp:
        os.chmod(temp, 0o700)
        archive = Path(temp) / 'source.tar'
        epoch = source_archive(args.repo, args.revision, archive)
        submission = {'job': name, 'sourceRevision': args.revision, 'sourceDateEpoch': epoch,
                      'cacheOnly': args.cache_only, 'context': CONTEXT, 'namespace': NAMESPACE}
        fd = os.open(str(args.receipt) + '.submission.json', os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, 'w') as out:
            json.dump(submission, out, indent=2)
        try:
            kube('create', 'configmap', 'adam-image-builder-lock', '--from-literal=owner=' + owner)
            lock_owned = True
            # Never apply/delete another operator's Job or lease, and never
            # silently retry an uncertain submission of this exact source.
            job_created = True  # Includes uncertain create responses.
            kube('create', '-f', '-', data=json.dumps(job(args.revision, epoch, args.cache_only, name)).encode())
            pod = None
            while time.monotonic() - began < 900:
                state = json.loads(kube('get', 'pods', '-l', 'job-name=' + name, '-o', 'json').stdout)
                if state['items']:
                    candidate = state['items'][0]
                    pod = candidate['metadata']['name']
                    if builder_running(candidate):
                        break
                time.sleep(5)
            else:
                raise RuntimeError('builder container admission timed out')
            admission_seconds = time.monotonic() - began
            # Stream only tracked source over the existing Kubernetes API. No
            # bucket uploads, broad storage permission, or local build output.
            with archive.open('rb') as src:
                subprocess.run(['kubectl', '--context', CONTEXT, '-n', NAMESPACE, 'exec', '-i', pod, '-c', 'builder', '--', 'sh', '-c', 'cat > /source/source.tar && touch /source/ready'], stdin=src, check=True)
            logs = subprocess.run(['kubectl', '--context', CONTEXT, '-n', NAMESPACE, 'logs', '-f', pod, '-c', 'builder'], check=False)
            # Completion leaves the receipt inside an exited container. Copy it
            # to termination message so Kubernetes retains it after stop.
            while time.monotonic() - began < 3900:
                state = json.loads(kube('get', 'pod', pod, '-o', 'json').stdout)
                status = next((x for x in state['status'].get('containerStatuses', []) if x['name'] == 'builder'), None)
                if status and 'terminated' in status['state']:
                    ended = status['state']['terminated']
                    if ended['exitCode'] != 0:
                        raise RuntimeError('image builder failed; inspect Job logs before retrying')
                    receipt = json.loads(ended['message'])
                    receipt.update(logStreamInterrupted=logs.returncode != 0, job=name, admissionSeconds=round(admission_seconds, 2), wallSeconds=round(time.monotonic()-began, 2))
                    Path(args.receipt).write_text(json.dumps(receipt, indent=2) + '\n'); os.chmod(args.receipt, 0o600)
                    break
                time.sleep(5)
            else:
                raise RuntimeError('builder completion uncertain')
        finally:
            if job_created:
                save_diagnostics(name, args.receipt)
                deleted = kube('delete', 'job', name, '--ignore-not-found=true', '--wait=true', '--timeout=120s', check=False)
                kube('wait', '--for=delete', 'pod', '-l', 'job-name=' + name, '--timeout=120s', check=False)
                remaining = kube('get', 'pods', '-l', 'job-name=' + name, '-o', 'json', check=False)
                missing = kube('get', 'job', name, '--ignore-not-found=true', '-o', 'json', check=False)
                stopped = (deleted.returncode == 0 and missing.returncode == 0 and not missing.stdout.strip()
                           and remaining.returncode == 0 and not json.loads(remaining.stdout)['items'])
            if lock_owned and (not job_created or stopped):
                current = json.loads(kube('get', 'configmap', 'adam-image-builder-lock', '-o', 'json').stdout)
                if current['data']['owner'] == owner:
                    kube('delete', 'configmap', 'adam-image-builder-lock')
            elif lock_owned:
                print('Builder stop uncertain: publisher lock retained; reconcile its Job before reuse.')



def verify_artifacts(receipt, revision, inspect):
    """Verify existing images for handoff. This never creates a build Job."""
    validate_revision(revision)
    if receipt.get('sourceRevision') != revision or receipt.get('cacheOnly') is not False:
        raise ValueError('receipt is not a publication of the accepted source')
    result = dict(receipt)
    verified = {}
    for target in ('branch-agent', 'adam-runs'):
        digest = receipt.get('images', {}).get(target)
        if not isinstance(digest, str) or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
            raise ValueError('receipt lacks an immutable image digest')
        ref = REGISTRY + '/adam-' + (target[5:] if target.startswith('adam-') else target) + '@' + digest
        image = inspect(ref)
        labels = image['Config'].get('Labels', {})
        if (labels.get('org.opencontainers.image.revision') != revision or
            labels.get('org.opencontainers.image.source') != 'https://github.com/gethamster/adam' or
            ref not in image.get('RepoDigests', [])):
            raise ValueError('image digest or source identity mismatch; promotion held')
        verified[target] = {'reference': ref, 'labels': labels}
    result['verifiedArtifacts'] = verified
    result['artifactIdentityVerified'] = True
    result['runtimeValidation'] = 'required separately before promotion'
    return result


def select_image(remote, ref):
    """Keep the index digest while validating its unique Linux amd64 config."""
    manifest = remote['manifest']
    if manifest['digest'] != ref.split('@')[1]:
        raise ValueError('registry returned a different immutable manifest digest')
    images = remote['image']
    if 'manifests' in manifest:
        matches = [x for x in manifest['manifests']
                   if x.get('platform', {}).get('os') == 'linux' and
                   x.get('platform', {}).get('architecture') == 'amd64']
        if len(matches) != 1:
            raise ValueError('index must have exactly one Linux amd64 manifest')
        # Imagetools may return the selected config directly for a one-platform
        # provenance index, or a platform-keyed config map for multiple platforms.
        candidates = [images] if 'os' in images else images.values()
        configs = [x for x in candidates if isinstance(x, dict) and
                   x.get('os') == 'linux' and x.get('architecture') == 'amd64']
        if len(configs) != 1:
            raise ValueError('index has an ambiguous or missing Linux amd64 config')
        image = configs[0]
    else:
        image = images
    if image.get('os') != 'linux' or image.get('architecture') != 'amd64':
        raise ValueError('unexpected image platform')
    return {'RepoDigests': [ref], 'Config': image['config']}


def inspect_existing(ref):
    # Read manifest/config only; no layer download, image build or cluster Job.
    output = subprocess.check_output(['docker', 'buildx', 'imagetools', 'inspect', ref,
        '--format', '{"manifest":{{json .Manifest}},"image":{{json .Image}}}'])
    remote = json.loads(output)
    selected = select_image(remote, ref)
    if 'manifests' in remote['manifest']:
        child = next(x for x in remote['manifest']['manifests']
                     if x.get('platform', {}).get('os') == 'linux' and
                     x.get('platform', {}).get('architecture') == 'amd64')
        child_ref = ref.split('@')[0] + '@' + child['digest']
        child_output = subprocess.check_output(['docker', 'buildx', 'imagetools', 'inspect', child_ref,
            '--format', '{"manifest":{{json .Manifest}},"image":{{json .Image}}}'])
        child_image = select_image(json.loads(child_output), child_ref)
        if selected['Config'] != child_image['Config']:
            raise ValueError('selected config does not match the approved runtime child')
    return selected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--revision', required=True, type=validate_revision)
    parser.add_argument('--repo', type=Path, required=True)
    parser.add_argument('--cache-only', action='store_true')
    parser.add_argument('--receipt', default='adam-build-receipt.json')
    parser.add_argument('--reuse-receipt', type=Path, help='Verify existing immutable artifacts without building')
    parser.add_argument('--render', action='store_true', help='Print reviewable resources; makes no cluster changes')
    args = parser.parse_args()
    if args.reuse_receipt:
        receipt = verify_artifacts(json.loads(args.reuse_receipt.read_text()), args.revision, inspect_existing)
        Path(args.receipt).write_text(json.dumps(receipt, indent=2) + '\n')
        os.chmod(args.receipt, 0o600)
    elif args.render:
        epoch = int(subprocess.check_output(['git', '-C', str(args.repo), 'show', '-s', '--format=%ct', args.revision]))
        print(json.dumps({'apiVersion': 'v1', 'kind': 'List', 'items': resources()+[job(args.revision, epoch, args.cache_only)]}, indent=2))
    else:
        run(args)


if __name__ == '__main__':
    main()
