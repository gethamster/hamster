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


def r2_writer_secret():
    """The Secret Manager reference of the public mirror's R2 writer: (project, name)."""
    project = os.environ.get('SYSTEM_R2_SECRET_PROJECT', '')
    name = os.environ.get('SYSTEM_R2_SECRET_NAME', '')
    if not re.fullmatch(r'[a-z][a-z0-9-]{4,28}[a-z0-9]', project):
        raise ValueError('SYSTEM_R2_SECRET_PROJECT must select the R2 writer secret project')
    if not re.fullmatch(r'[A-Za-z0-9_-]{1,255}', name):
        raise ValueError('SYSTEM_R2_SECRET_NAME must select the R2 writer secret')
    return project, name


def r2_destination():
    """The public mirror's R2 account and bucket, and the endpoint they imply."""
    account = os.environ.get('SYSTEM_R2_ACCOUNT_ID', '')
    bucket = os.environ.get('SYSTEM_R2_BUCKET', '')
    if not re.fullmatch(r'[0-9a-f]{32}', account):
        raise ValueError('SYSTEM_R2_ACCOUNT_ID must select the R2 account')
    if not re.fullmatch(r'[a-z0-9][a-z0-9-]{1,61}[a-z0-9]', bucket):
        raise ValueError('SYSTEM_R2_BUCKET must select the public R2 bucket')
    return {'account_id': account, 'bucket': bucket,
            'endpoint': f'https://{account}.r2.cloudflarestorage.com'}
