"""Verify release payloads against a bounded set of operator-trusted EC keys."""
from pathlib import Path
import re
import subprocess
import tempfile

MAX_KEY_BYTES = 16384
MAX_KEYS = 4
MAX_SIGNATURE_BYTES = 104
PUBLIC_KEY = re.compile(rb'-----BEGIN PUBLIC KEY-----\s+[A-Za-z0-9+/=\s]+-----END PUBLIC KEY-----')


def verify_signature(payload, signature, public_key):
    """Authenticate exact bytes with P256/SHA256 or P384/SHA384 trusted keys."""
    public_key = Path(public_key)
    if (public_key.is_symlink() or not public_key.is_file()
            or public_key.stat().st_size > MAX_KEY_BYTES):
        raise ValueError('invalid release trust key file')
    if not 8 <= len(signature) <= MAX_SIGNATURE_BYTES:
        raise ValueError('invalid release signature size')
    raw = public_key.read_bytes()
    blocks = PUBLIC_KEY.findall(raw)
    if not 1 <= len(blocks) <= MAX_KEYS or PUBLIC_KEY.sub(b'', raw).strip():
        raise ValueError('invalid release trust key bundle')
    with tempfile.TemporaryDirectory(prefix='release-signature-') as temporary:
        root = Path(temporary)
        payload_path, signature_path = root / 'payload', root / 'signature'
        payload_path.write_bytes(payload)
        signature_path.write_bytes(signature)
        keys = []
        for index, block in enumerate(blocks):
            path = root / f'key-{index}.pem'
            path.write_bytes(block + b'\n')
            inspected = subprocess.run(['openssl', 'pkey', '-pubin', '-in', str(path),
                                        '-text_pub', '-noout'], capture_output=True, check=False)
            if inspected.returncode:
                raise ValueError('invalid release trust key')
            if b'ASN1 OID: prime256v1' in inspected.stdout:
                keys.append((path, 'sha256', 72))
            elif b'ASN1 OID: secp384r1' in inspected.stdout:
                keys.append((path, 'sha384', 104))
            else:
                raise ValueError('release trust key must use P256 or P384')
        # Validate every key before accepting any signature, including keys later
        # in the bundle than the one that signed this release.
        for path, digest, bound in keys:
            if len(signature) > bound:
                continue
            checked = subprocess.run(['openssl', 'dgst', '-' + digest, '-verify', str(path),
                                      '-signature', str(signature_path), str(payload_path)],
                                     capture_output=True, check=False)
            if checked.returncode == 0:
                return
    raise ValueError('release signature verification failed')
