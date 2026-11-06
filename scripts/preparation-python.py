"""Verified, installation-owned interpreter for repository discovery."""
import hashlib
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tarfile
import tempfile


def digest(path):
    result = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''): result.update(chunk)
    return result.hexdigest()


def download(pin, output):
    if not pin['uri'].startswith('https://github.com/astral-sh/python-build-standalone/releases/download/'):
        raise ValueError('Python runtime must use its pinned upstream release')
    subprocess.run(['curl', '--fail', '--silent', '--show-error', '--location', '--proto', '=https', '--proto-redir', '=https',
                    '--connect-timeout', '10', '--max-time', '300', '--max-filesize', str(pin['bytes']),
                    '--output', str(output), pin['uri']], check=True)
    if output.stat().st_size != pin['bytes'] or digest(output) != pin['sha256']:
        output.unlink()
        raise ValueError('Python runtime archive differs from its installation pin')


def unpack(archive, pin, state):
    if archive.stat().st_size != pin['bytes'] or digest(archive) != pin['sha256']:
        raise ValueError('Python runtime archive differs from its installation pin')
    destination = state / ('python-' + pin['sha256'])
    executable = destination / 'python/bin/python3.12'
    if destination.exists():
        return supported(executable)
    with tempfile.TemporaryDirectory(prefix='python-staging-', dir=state) as temporary:
        root = Path(temporary).resolve()
        links = []
        with tarfile.open(archive) as source:
            count = total = 0
            seen = set()
            for member in source:
                relative = PurePosixPath(member.name)
                count += 1
                total += member.size
                if (relative.is_absolute() or '..' in relative.parts or '\\' in member.name
                        or member.name in seen or count > 50000 or total > 1024**3
                        or member.mode & 0o7000 or not (member.isdir() or member.isfile() or member.issym())):
                    raise ValueError('Unsafe Python runtime archive')
                seen.add(member.name)
                target = root / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                if member.isdir(): target.mkdir(exist_ok=True)
                elif member.issym(): links.append((target, member.linkname))
                else:
                    with source.extractfile(member) as content, target.open('xb') as output:
                        shutil.copyfileobj(content, output)
                    target.chmod(0o755 if member.mode & 0o111 else 0o644)
            for target, link in links:
                if not (target.parent / link).resolve().is_relative_to(root) or Path(link).is_absolute():
                    raise ValueError('Python runtime link escapes its installation')
                target.symlink_to(link)
        supported(root / 'python/bin/python3.12')
        root.rename(destination)
    return executable


def supported(executable):
    subprocess.run([str(executable), '-I', '-c', 'import sys,tomllib; assert sys.version_info >= (3,11)'],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return Path(executable).resolve()


def discover():
    for name in ['python3.14', 'python3.13', 'python3.12', 'python3.11', 'python3']:
        executable = shutil.which(name)
        if executable:
            try: return supported(executable)
            except (OSError, subprocess.SubprocessError): pass
    return None
