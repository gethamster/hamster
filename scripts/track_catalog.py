"""Resolve operator-owned locations in the checked-in release catalog template."""
import copy
import json
import os
from pathlib import Path
import re

_NAMES = ('SYSTEM_ARTIFACT_BUCKET', 'SYSTEM_PROJECT_ID', 'SYSTEM_INSTANCE_ID')
_TOKEN = re.compile(r'\$\{([^}]+)\}')
_PATTERNS = {
    'SYSTEM_ARTIFACT_BUCKET': r'[a-z0-9][a-z0-9._-]{1,61}[a-z0-9]',
    'SYSTEM_PROJECT_ID': r'[a-z][a-z0-9-]{4,28}[a-z0-9]',
    'SYSTEM_INSTANCE_ID': r'[a-z][a-z0-9-]{0,62}',
}


def _value(name, env):
    if name not in _NAMES:
        raise ValueError('unsupported release catalog placeholder')
    value = env.get(name, '')
    if not isinstance(value, str) or not re.fullmatch(_PATTERNS[name], value) or '..' in value:
        raise ValueError(name + ' must select the release catalog location')
    return value


def _map(value, transform):
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            selected = transform(key)
            if selected in result:
                raise ValueError('release catalog key collision')
            result[selected] = _map(item, transform)
        return result
    if isinstance(value, list):
        return [_map(item, transform) for item in value]
    return transform(value) if isinstance(value, str) else copy.deepcopy(value)


def resolve(value, env=None):
    """Resolve only the three declared location placeholders; never shell-expand."""
    environment = os.environ if env is None else env
    def expand(text):
        result = _TOKEN.sub(lambda match: _value(match[1], environment), text)
        if '${' in result:
            raise ValueError('malformed release catalog placeholder')
        return result
    return _map(value, expand)


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate release catalog field')
        result[key] = value
    return result


def _invalid_constant(value):
    raise ValueError('invalid JSON constant in release catalog')


def load(path, env=None):
    data = Path(path).read_bytes()
    if len(data) > 2 * 1024**2:
        raise ValueError('release catalog exceeds size limit')
    return resolve(json.loads(data, object_pairs_hook=_unique,
                              parse_constant=_invalid_constant), env)


def template(value, env=None):
    """Remove exact enrolled location prefixes before proposing source changes."""
    environment = os.environ if env is None else env
    bucket = _value('SYSTEM_ARTIFACT_BUCKET', environment)
    project = _value('SYSTEM_PROJECT_ID', environment)
    instance = _value('SYSTEM_INSTANCE_ID', environment)
    def contract(text):
        if text == instance + '-linux-x86_64' and text != 'standalone-linux-x86_64':
            return '${SYSTEM_INSTANCE_ID}-linux-x86_64'
        for scheme in ('gs://', 's3://'):
            text = text.replace(scheme + bucket + '/', scheme + '${SYSTEM_ARTIFACT_BUCKET}/')
        text = text.replace('.pkg.dev/' + project + '/', '.pkg.dev/${SYSTEM_PROJECT_ID}/')
        prefix = instance + '-v'
        if text.startswith(prefix):
            text = '${SYSTEM_INSTANCE_ID}-v' + text[len(prefix):]
        return text.replace('/releases/' + prefix, '/releases/${SYSTEM_INSTANCE_ID}-v')
    result = _map(value, contract)
    if resolve(result, environment) != value:
        raise ValueError('release catalog templating changed artifact identity')
    return result


def is_standalone_target(target, env=None):
    """Recognize the canonical target or the exact operator-enrolled instance."""
    if target == 'standalone-linux-x86_64':
        return True
    environment = os.environ if env is None else env
    return ('SYSTEM_INSTANCE_ID' in environment and
            target == _value('SYSTEM_INSTANCE_ID', environment) + '-linux-x86_64')
