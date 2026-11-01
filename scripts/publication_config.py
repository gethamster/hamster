"""Operator-owned publication locations shared by release tooling."""
import os
import re


def project_id():
    value = os.environ.get('SYSTEM_PROJECT_ID', '')
    if not re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', value):
        raise ValueError('SYSTEM_PROJECT_ID must select the publication project')
    return value


def artifact_prefix():
    value = os.environ.get('SYSTEM_ARTIFACT_BUCKET', '')
    if not re.fullmatch(r'[a-z0-9][a-z0-9._-]{1,61}[a-z0-9]', value) or '..' in value:
        raise ValueError('SYSTEM_ARTIFACT_BUCKET must select the publication bucket')
    return 'gs://' + value
