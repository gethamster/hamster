# AWS parity after the December merge

The AWS branch now includes main’s OpenAI-compatible connections, workspace
credential relay, identity changes and broker billing flow. Bedrock signs
Anthropic Messages with the workload role. It shares hosted admission,
separate coding budgets and usage reporting with Vertex. Compatible endpoints
remain separate connections behind the existing operator switch.

## Remaining differences

- The packaged Bedrock route supports Claude model IDs and US inference
  profiles. Google federation, Gemini and direct OpenShell Vertex sessions
  still require Google infrastructure. Bedrock coding uses the relay.
- The cluster installer and local Google development setup still use Google
  tooling. EKS provisioning, KMS signing and controller enrollment belong to
  the infrastructure repository. Coordinate the P-384 trust rollout before
  publishing active selections. Retain historical keys for archive verification.
- The infrastructure rollback check also needs to recognize the additive
  Bedrock constraint before promoting this migration. The migration preserves
  the checksum history of installations that ran the earlier AWS version.
- The dashboard owns invoice recovery. Confirm that it reconciles replayed
  Bedrock receipts once and charges the correct tenant.

## Checks that need AWS access

Verify EKS workload identity and rotation, signed Bedrock streaming and usage
after interruption, Chief and coding calls, compatible endpoint isolation,
and login and invitation flows. Exercise S3 version deletion, Our Git reads
and writes, ECR digest pulls, EC2 update identity, KMS signature verification
and rollback on a test tenant. No AWS resources were changed for this merge.
