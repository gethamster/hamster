#!/usr/bin/env python3
"""Refuse a release payload that names the machine or person that built it.

Every file is read, binaries included, and archives inside the payload (.tar,
.tar.gz, .tgz) are opened and read too. A finding is one of:

- ``build-folder``: a folder the build ran in (its checkout, work or cache folder).
- ``builder-user``: the user name of the account that built it, as a whole word.
- ``home-path``: any ``/Users/<name>/`` or ``/home/<name>/`` path.

Only ``home-path`` findings can be allowed, and only by an entry in the explicit
allow-list (``distribution/payload-privacy-allow.json``): known source text such as
upstream documentation or an upstream binary built elsewhere. Each entry names the
component, a path pattern inside its archive and the exact paths it allows, with a
reason. A build folder or the builder's user name is never allowed.

    payload_privacy.py --component studio --archive studio.tar.gz \\
        --build-folder /Users/builder/cache --builder-user builder

exits 1 and prints each finding when the payload names its builder, 0 otherwise.
"""
import argparse
import fnmatch
import gzip
import io
import json
from pathlib import Path
import re
import sys
import tarfile

ALLOW = Path(__file__).resolve().parents[1] / 'distribution/payload-privacy-allow.json'
HOME_PATH = re.compile(rb'/(?:Users|home)/[A-Za-z0-9._-]+/')
CHUNK = 8 * 1024 * 1024
OVERLAP = 4096
GZIP_MAGIC = b'\x1f\x8b'
TAR_MAGIC_END = 262
BUFFERED = 64 * 1024 * 1024
MAX_DEPTH = 3
USER = re.compile(r'[A-Za-z0-9._-]{3,64}\Z')
WORD = re.compile(rb'[A-Za-z0-9_]')


def load_allow(path=None):
    """The validated allow-list: component -> [(path pattern, frozenset of allowed paths)]."""
    value = json.loads(Path(path or ALLOW).read_text())
    entries = value.get('entries') if isinstance(value, dict) else None
    if not isinstance(value, dict) or value.get('schema_version') != 1 or not isinstance(entries, list):
        raise ValueError('payload privacy allow-list needs schema_version 1 and entries')
    allowed = {}
    for entry in entries:
        if (not isinstance(entry, dict) or set(entry) != {'component', 'path', 'matches', 'reason'}
                or not all(isinstance(entry[name], str) and entry[name] for name in ('component', 'path', 'reason'))
                or not isinstance(entry['matches'], list) or not entry['matches']
                or not all(isinstance(item, str) and HOME_PATH.fullmatch(item.encode()) for item in entry['matches'])):
            raise ValueError('each allow-list entry has component, path, matches (home paths) and reason')
        allowed.setdefault(entry['component'], []).append((entry['path'], frozenset(entry['matches'])))
    return allowed


def needles(folders, users):
    """Byte strings that name the build: each folder (with its /private twin) and each user name."""
    values = {}
    for folder in folders:
        folder = folder.rstrip('/')
        if len(folder) <= 1 or not folder.startswith('/'):
            continue
        values[folder.encode()] = 'build-folder'
        if folder.startswith('/private/'):
            values[folder[len('/private'):].encode()] = 'build-folder'
        elif folder.startswith(('/tmp/', '/var/')):
            values[('/private' + folder).encode()] = 'build-folder'
    for user in users:
        if not USER.fullmatch(user):
            raise ValueError('a builder user name has 3 to 64 letters, digits, dots, dashes or underscores')
        values[user.encode()] = 'builder-user'
    return values


def whole_word(data, word):
    """Whether `word` appears in `data` on its own, not inside a longer name."""
    start = data.find(word)
    while start >= 0:
        end = start + len(word)
        if not WORD.fullmatch(data[start - 1:start] or b'.') and not WORD.fullmatch(data[end:end + 1] or b'.'):
            return True
        start = data.find(word, start + 1)
    return False


def scan_stream(stream, named):
    """Findings (kind, match) in one file, read in overlapping chunks."""
    found, tail = set(), b''
    while True:
        chunk = stream.read(CHUNK)
        if not chunk:
            break
        data = tail + chunk
        for needle, kind in named.items():
            if (needle in data) if kind == 'build-folder' else whole_word(data, needle):
                found.add((kind, needle.decode('utf-8', 'replace')))
        # A folder and its /private twin name the same place: report the longer one.
        folders = sorted((match for kind, match in found if kind == 'build-folder'), key=len, reverse=True)
        found -= {('build-folder', match) for match in folders[1:] if any(match in longer for longer in folders[:1])}
        for match in HOME_PATH.finditer(data):
            found.add(('home-path', match.group().decode('utf-8', 'replace')))
        tail = data[-OVERLAP:]
    return found


def scan_tar(stream, prefix, named, depth, findings):
    with tarfile.open(fileobj=stream, mode='r|') as tar:
        for member in tar:
            if not member.isfile():
                continue
            path = prefix + member.name.removeprefix('./')
            scan_file(io.BufferedReader(tar.extractfile(member), CHUNK), path, named, depth, findings)


def scan_file(content, path, named, depth, findings):
    """Scan one file. Gzip content is read decompressed, and a tar archive (an image
    layer, a bundled tarball) is read for its own files: compressed bytes say nothing."""
    if depth < MAX_DEPTH and content.peek(2)[:2] == GZIP_MAGIC:
        content = io.BufferedReader(gzip.GzipFile(fileobj=content), CHUNK)
    if depth < MAX_DEPTH and content.peek(TAR_MAGIC_END)[257:TAR_MAGIC_END] == b'ustar':
        head = content.read(BUFFERED)
        if len(head) < BUFFERED:
            # Small enough to keep: a damaged archive (a test fixture) is read as plain bytes.
            try:
                scan_tar(io.BytesIO(head), path + '!', named, depth + 1, findings)
                return
            except (tarfile.TarError, EOFError, OSError):
                content = io.BytesIO(head)
        else:
            scan_tar(io.BufferedReader(Joined(head, content), CHUNK), path + '!', named, depth + 1, findings)
            return
    findings.extend({'path': path, 'kind': kind, 'match': match} for kind, match in scan_stream(content, named))


class Joined(io.RawIOBase):
    """Bytes already read, then the rest of the stream."""

    def __init__(self, head, rest):
        self.head, self.rest = memoryview(head), rest

    def readable(self):
        return True

    def readinto(self, buffer):
        if self.head:
            size = min(len(buffer), len(self.head))
            buffer[:size] = self.head[:size]
            self.head = self.head[size:]
            return size
        data = self.rest.read(len(buffer))
        buffer[:len(data)] = data
        return len(data)


def scan(path, component, folders=(), users=(), allow=None):
    """Findings in the archive or directory at `path` that the allow-list does not cover."""
    named = needles(folders, users)
    findings = []
    path = Path(path)
    if path.is_dir():
        for file in sorted(item for item in path.rglob('*') if item.is_file() and not item.is_symlink()):
            relative = file.relative_to(path).as_posix()
            with file.open('rb', buffering=CHUNK) as stream:
                scan_file(stream, relative, named, 1, findings)
    else:
        with path.open('rb') as stream:
            reader = io.BufferedReader(gzip.GzipFile(fileobj=stream), CHUNK) if path.name.endswith(('.gz', '.tgz')) else stream
            scan_tar(reader, '', named, 0, findings)
    rules = (load_allow() if allow is None else allow).get(component, [])
    return sorted((item for item in findings
                   if not (item['kind'] == 'home-path'
                           and any(fnmatch.fnmatchcase(item['path'], pattern) and item['match'] in matches
                                   for pattern, matches in rules))),
                  key=lambda item: (item['path'], item['kind'], item['match']))


def describe(component, findings, limit=20):
    """Plain lines for a report: what each finding names, where."""
    lines = [f"{component}: {item['path']} names a {item['kind'].replace('-', ' ')}: {item['match']}"
             for item in findings[:limit]]
    if len(findings) > limit:
        lines.append(f'{component}: {len(findings) - limit} more')
    return lines


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--component', required=True)
    parser.add_argument('--archive', type=Path, required=True, help='a .tar.gz payload or an unpacked directory')
    parser.add_argument('--build-folder', action='append', default=[])
    parser.add_argument('--builder-user', action='append', default=[])
    parser.add_argument('--allow', type=Path, default=ALLOW)
    parser.add_argument('--json', action='store_true')
    args = parser.parse_args(argv)
    findings = scan(args.archive, args.component, args.build_folder, args.builder_user, load_allow(args.allow))
    if args.json:
        print(json.dumps({'component': args.component, 'findings': findings}))
    else:
        print('\n'.join(describe(args.component, findings, limit=len(findings))) or f'{args.component}: clean')
    return 1 if findings else 0


if __name__ == '__main__':
    sys.exit(main())
