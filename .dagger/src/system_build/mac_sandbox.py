"""The Mac workspace has no hosted model broker or attached cloud account."""
import json


def local_model(variables):
    values = json.loads(variables)
    provider = values['MODEL_PROVIDER']
    if (values['EXECUTION_PROFILE'] != 'local' or values['SANDBOX_BACKEND'] != 'process'
            or provider in ('vertex', 'bedrock')):
        raise ValueError('The Mac sandbox needs a local model. Use the local Linux agent settings.')
    return (f"SYSTEM_AGENT_MODEL_PROVIDER='{provider}'\n"
            f"SYSTEM_AGENT_MODEL_ID='{values['MODEL_ID']}'\n")
