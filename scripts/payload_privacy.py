#!/usr/bin/env python3
"""Refuse a release payload that carries a secret or credential.

Every file is read, binaries included, and archives inside the payload (.tar,
.tar.gz, .tgz) are opened and read too. A finding is one of:

- ``private-key``: a PEM private key block with key material after its header.
- ``service-account-key``: a cloud service-account JSON key (its private key id).
- ``aws-key``: an AWS access key id (AKIA/ASIA).
- ``github-token``: a GitHub token (gh*_ or github_pat_).
- ``slack-token``: a Slack token (xox*-).
- ``api-key``: an Anthropic, OpenRouter or OpenAI key (sk-...).
- ``google-key``: a Google API key (AIza) or OAuth client secret (GOCSPX-).
- ``jwt``: a signed JSON Web Token.
- ``url-credential``: a password in a URL (scheme://user:password@host).
- ``password``: a password or secret assigned a real-looking quoted value.

User names, home folders and build paths are not findings: they name a developer,
not a credential. Obvious placeholders (EXAMPLE, your_..., xxxx, ${VAR}, well-known
documentation tokens) and test fixtures (files under test, tests, testdata,
fixtures, examples or __tests__ folders, and *_test.* / *.test.* / *.spec.* files)
are ignored. Anything else is allowed only by an entry in the explicit allow-list
(``distribution/payload-privacy-allow.json``): component, a path pattern inside its
archive, the finding kinds it allows there and a reason.

A finding's ``match`` never holds the secret: only its kind, first characters and
length, so a report is safe to post.

    payload_privacy.py --component studio --archive studio.tar.gz

exits 1 and prints each finding when the payload carries a secret, 0 otherwise.
"""
import argparse
import base64
import fnmatch
import gzip
import io
import json
import math
from pathlib import Path
import re
import sys
import tarfile

ALLOW = Path(__file__).resolve().parents[1] / 'distribution/payload-privacy-allow.json'
CHUNK = 8 * 1024 * 1024
OVERLAP = 8192
GZIP_MAGIC = b'\x1f\x8b'
TAR_MAGIC_END = 262
BUFFERED = 64 * 1024 * 1024
MAX_DEPTH = 3

# A PEM key header followed by optional headers (encrypted keys) and real base64 key
# material; a bare header string (openssl's own format text) is not a key. Also read
# inside JSON strings, where line ends are the two characters \n.
NEWLINE = rb'(?:\r?\n|\\r?\\n)'
PATTERNS = (
    ('private-key', re.compile(rb'-----BEGIN (?:[A-Z0-9]+ ){0,3}PRIVATE KEY-----' + NEWLINE
                               + rb'(?:[A-Za-z-]+: [^\r\n\\]{1,200}' + NEWLINE + rb'){0,4}' + NEWLINE + rb'?'
                               + rb'[A-Za-z0-9+/]{60,}')),
    ('service-account-key', re.compile(rb'"private_key_id"\s*:\s*"[0-9a-f]{40}"')),
    ('aws-key', re.compile(rb'(?<![A-Za-z0-9])(?:AKIA|ASIA)[0-9A-Z]{16}(?![A-Za-z0-9])')),
    ('github-token', re.compile(rb'(?<![A-Za-z0-9_])(?:gh[pousr]_[A-Za-z0-9]{36,251}|github_pat_[A-Za-z0-9_]{70,})(?![A-Za-z0-9_])')),
    ('slack-token', re.compile(rb'(?<![A-Za-z0-9])xox[abposr]-[0-9]{6,}-[0-9A-Za-z-]{8,}')),
    ('api-key', re.compile(rb'(?<![A-Za-z0-9_-])sk-(?:ant-(?:api|admin)[0-9]{2}-[A-Za-z0-9_-]{60,}'
                           rb'|or-v1-[0-9a-f]{64}'
                           rb'|(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{16,}T3BlbkFJ[A-Za-z0-9_-]{16,})')),
    ('google-key', re.compile(rb'(?<![A-Za-z0-9_-])(?:AIza[0-9A-Za-z_-]{35}|GOCSPX-[0-9A-Za-z_-]{28})(?![A-Za-z0-9_-])')),
    ('jwt', re.compile(rb'(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{22,}')),
    ('url-credential', re.compile(rb'(?<![A-Za-z0-9+.-])[a-z][a-z0-9+.-]{1,15}://([^\s:/@"\'<>`]{1,64}):'
                                  rb'([^\s:/@"\'<>`]{8,128})@([A-Za-z0-9.-]{1,253})')),
    ('password', re.compile(rb'(?i)(?<![A-Za-z0-9])(?:password|passwd|secret|client_secret|secret_key|api_key|apikey'
                            rb'|access_key|auth_token|access_token)["\']?\s{0,3}(?:=|:|=>)\s{0,3}["\']([^"\'\s\\]{12,128})["\']')),
)

# Values that are documentation, defaults or templates, not credentials.
PLACEHOLDER = re.compile(r'(?i)example|placeholder|dummy|fake|sample|changeme|change_me|redacted|your[_-]|'
                         r'my[_-]?(?:password|secret|token|key)|xxxx|\*\*\*|\.\.\.|<|>|\$\{|\{\{|%s|\$[A-Z_]|'
                         r'process\.env|os\.environ|getenv|not[_ -]?(?:a|actually)[_ -]|insecure|secret[_-]?here')
KNOWN = {
    b'SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c',  # the jwt.io documentation token's signature
}
DEMO_JWT = re.compile(rb'supabase-demo|"sub":\s*"1234567890"')
LOCAL_HOSTS = re.compile(rb'(?i)localhost|127\.0\.0\.1|0\.0\.0\.0|\[?::1\]?|host|hostname|(?:.*\.)?example\.(?:com|org|net)')
FIXTURE = re.compile(r'(?:^|[/!])(?:tests?|testdata|test[_-]data|testing|__tests__|__mocks__|fixtures?|__fixtures__|'
                     r'spec|specs|examples?)/|(?:_test|\.test|\.spec)\.[^/!.]+$|(?:^|[/!])test_[^/!]*\.py$'
                     r'|(?:^|[/!])(?:tests?|fixtures?|mocks?|test_?utils?)\.[^/!]+$')
# Rust source keeps its unit tests in the same file, after this attribute.
RUST_TESTS = b'#[cfg(test)]'
KINDS = frozenset(kind for kind, _ in PATTERNS)


def load_allow(path=None):
    """The validated allow-list: component -> [(path pattern, frozenset of allowed kinds)]."""
    value = json.loads(Path(path or ALLOW).read_text())
    entries = value.get('entries') if isinstance(value, dict) else None
    if not isinstance(value, dict) or value.get('schema_version') != 2 or not isinstance(entries, list):
        raise ValueError('payload secret allow-list needs schema_version 2 and entries')
    allowed = {}
    for entry in entries:
        if (not isinstance(entry, dict) or set(entry) != {'component', 'path', 'kinds', 'reason'}
                or not all(isinstance(entry[name], str) and entry[name] for name in ('component', 'path', 'reason'))
                or not isinstance(entry['kinds'], list) or not entry['kinds']
                or not all(item in KINDS for item in entry['kinds'])):
            raise ValueError('each allow-list entry has component, path, kinds (finding kinds) and reason')
        allowed.setdefault(entry['component'], []).append((entry['path'], frozenset(entry['kinds'])))
    return allowed


def entropy(value):
    counts = {}
    for character in value:
        counts[character] = counts.get(character, 0) + 1
    return -sum(count / len(value) * math.log2(count / len(value)) for count in counts.values())


def decoded(text):
    """`text` read as base64, when it decodes to plain text: placeholders hide there too."""
    try:
        value = base64.b64decode(text + '=' * (-len(text) % 4), validate=True).decode('ascii')
    except ValueError:
        return ''
    return value if value.strip().isprintable() else ''


def real_looking(value):
    """A value that could be a credential: long, varied and not a template or placeholder."""
    text = value.decode('utf-8', 'replace')
    return (not PLACEHOLDER.search(text) and not PLACEHOLDER.search(decoded(text)) and len(set(text)) >= 8 and entropy(text) >= 3.0
            and any(character.isdigit() for character in text) and any(character.isalpha() for character in text))


def jwt_placeholder(token):
    if token.rsplit(b'.', 1)[-1] in KNOWN:
        return True
    body = token.split(b'.')[1]
    try:
        claims = base64.urlsafe_b64decode(body + b'=' * (-len(body) % 4))
    except ValueError:
        return True
    return not claims.startswith(b'{') or bool(DEMO_JWT.search(claims))


def secret(kind, match):
    """The credential a match carries, or None when it is a placeholder."""
    value = match.group()
    if kind == 'url-credential':
        user, password, host = match.group(1), match.group(2), match.group(3)
        if password == user or LOCAL_HOSTS.fullmatch(host) or not real_looking(password):
            return None
        return password
    if kind == 'password':
        return match.group(1) if real_looking(match.group(1)) else None
    if kind == 'jwt':
        return None if jwt_placeholder(value) else value
    if kind in ('private-key', 'service-account-key'):
        return value
    text = value.decode('utf-8', 'replace')
    if PLACEHOLDER.search(text) or len(set(text)) < 10:
        return None
    return value


def redact(kind, value):
    """What a report may show: the kind, the first characters and the length, never the secret."""
    text = value.decode('utf-8', 'replace')
    if kind == 'private-key':
        return text.split('-----', 2)[1] if '-----' in text else 'PRIVATE KEY'
    if kind == 'service-account-key':
        return 'private_key_id'
    shown = 0 if kind in ('password', 'url-credential') else 4  # the token type's prefix only
    return f'{text[:shown]}… ({len(text)} characters)'


def scan_stream(stream, rust=False):
    """Findings (kind, redacted match) in one file, read in overlapping chunks. In Rust
    source, matches after its #[cfg(test)] module are test fixtures and are skipped."""
    found, tail, tests = set(), b'', False
    while True:
        chunk = stream.read(CHUNK)
        if not chunk or tests:
            break
        data = tail + chunk
        end = data.find(RUST_TESTS) if rust else -1
        tests = end >= 0
        for kind, pattern in PATTERNS:
            for match in pattern.finditer(data, 0, end if tests else len(data)):
                value = secret(kind, match)
                if value is not None:
                    found.add((kind, redact(kind, value)))
        tail = data[-OVERLAP:]
    return found


def scan_tar(stream, prefix, depth, findings):
    with tarfile.open(fileobj=stream, mode='r|') as tar:
        for member in tar:
            if not member.isfile():
                continue
            path = prefix + member.name.removeprefix('./')
            scan_file(io.BufferedReader(tar.extractfile(member), CHUNK), path, depth, findings)


def scan_file(content, path, depth, findings):
    """Scan one file. Gzip content is read decompressed, and a tar archive (an image
    layer, a bundled tarball) is read for its own files: compressed bytes say nothing.
    Test fixtures are skipped: upstream sources ship deliberate example keys there."""
    if FIXTURE.search(path):
        return
    if depth < MAX_DEPTH and content.peek(2)[:2] == GZIP_MAGIC:
        content = io.BufferedReader(gzip.GzipFile(fileobj=content), CHUNK)
    if depth < MAX_DEPTH and content.peek(TAR_MAGIC_END)[257:TAR_MAGIC_END] == b'ustar':
        head = content.read(BUFFERED)
        if len(head) < BUFFERED:
            # Small enough to keep: a damaged archive is read as plain bytes.
            try:
                scan_tar(io.BytesIO(head), path + '!', depth + 1, findings)
                return
            except (tarfile.TarError, EOFError, OSError):
                content = io.BytesIO(head)
        else:
            scan_tar(io.BufferedReader(Joined(head, content), CHUNK), path + '!', depth + 1, findings)
            return
    try:
        found = scan_stream(content, rust=path.endswith('.rs'))
    except (EOFError, OSError, gzip.BadGzipFile):
        found = set()  # a damaged gzip member: its compressed bytes were not text
    findings.extend({'path': path, 'kind': kind, 'match': match} for kind, match in found)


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


def scan(path, component, allow=None):
    """Secrets in the archive or directory at `path` that the allow-list does not cover."""
    findings = []
    path = Path(path)
    if path.is_dir():
        for file in sorted(item for item in path.rglob('*') if item.is_file() and not item.is_symlink()):
            relative = file.relative_to(path).as_posix()
            with file.open('rb', buffering=CHUNK) as stream:
                scan_file(stream, relative, 1, findings)
    else:
        with path.open('rb') as stream:
            reader = io.BufferedReader(gzip.GzipFile(fileobj=stream), CHUNK) if path.name.endswith(('.gz', '.tgz')) else stream
            scan_tar(reader, '', 0, findings)
    rules = (load_allow() if allow is None else allow).get(component, [])
    return sorted((item for item in findings
                   if not any(fnmatch.fnmatchcase(item['path'], pattern) and item['kind'] in kinds
                              for pattern, kinds in rules)),
                  key=lambda item: (item['path'], item['kind'], item['match']))


def describe(component, findings, limit=20):
    """Plain lines for a report: what kind of secret each file carries, never its value."""
    lines = [f"{component}: {item['path']} carries a {item['kind'].replace('-', ' ')}: {item['match']}"
             for item in findings[:limit]]
    if len(findings) > limit:
        lines.append(f'{component}: {len(findings) - limit} more')
    return lines


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--component', required=True)
    parser.add_argument('--archive', type=Path, required=True, help='a .tar.gz payload or an unpacked directory')
    parser.add_argument('--allow', type=Path, default=ALLOW)
    parser.add_argument('--json', action='store_true')
    args = parser.parse_args(argv)
    findings = scan(args.archive, args.component, load_allow(args.allow))
    if args.json:
        print(json.dumps({'component': args.component, 'findings': findings}))
    else:
        print('\n'.join(describe(args.component, findings, limit=len(findings))) or f'{args.component}: clean')
    return 1 if findings else 0


if __name__ == '__main__':
    sys.exit(main())
