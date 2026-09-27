# Deploy Adam and Runs before the rest of the system

`scripts/adam_pair.py` installs the reviewed Adam and Runs images as one private StatefulSet. It requires real model credentials, Google OAuth configuration, explicit tenant/project grants, and durable runtime keys. It does not require the other products to be ready or change `full_conversation_host_ready`.

Run commands from the System checkout using CLI tools. The stack must specify the explicit GKE project, zone, cluster, matching kube context, `system-workloads` node pool, and two distinct existing environment Secret names. Images must match the repository's published digest lock. Prepare the closed edge with `scripts/adam_edge.py` first; it includes the managed certificate, reserved-address ingress, HTTP health BackendConfig, and closed public Service.

Supply two regular, non-symlink JSON files with permissions `0600`, each at most 64 KiB. Each file maps environment names to nonempty strings. Keep them outside the repository. Create corresponding Kubernetes Secrets separately using your approved credential workflow. The helper verifies their complete contents against the supplied files and never includes those values in manifests or command diagnostics.

Both files require these identity settings:

- `ADAM_RUNS_OIDC_ISSUER`, `ADAM_RUNS_OIDC_AUDIENCE`, and `ADAM_RUNS_OIDC_JWKS_URL`: the Google issuer, web OAuth client audience, and Google JWKS URL.
- `ADAM_RUNS_GRANTS_JSON`: a JSON array with each invited Google numeric `subject`, `tenant_id`, `project_id`, and nonempty `roles` drawn from `reader`, `contributor`, and `operator`.
- `ADAM_RUNS_AGENT_TOKEN`: the same durable random token, at least 32 bytes, in both files.
- `ADAM_BROWSER_PUBLIC_ORIGIN`: the exact HTTPS origin for the configured Adam host.

The conversation file also requires `ADAM_APP_ROOT=/app`, `ADAM_DB=/data/adam.db`, `ADAM_RUNS_API_URL=http://127.0.0.1:8080`, and the real `ANTHROPIC_API_KEY`. The Runs file also requires `ADAM_RUNS_DATABASE=/runs/runs.db`, `ADAM_RUNS_BIND=0.0.0.0:8080`, `ADAM_RUNS_ACCEPTANCE_HMAC_KEY` containing a base64-encoded 32-byte durable key, and `ADAM_BROWSER_GOOGLE_CLIENT_ID` plus `ADAM_BROWSER_GOOGLE_CLIENT_SECRET`. OAuth credentials belong only in Runs. Unsupported downstream credentials and settings are rejected. The reviewed
Delivery integration below permits one complete optional group in Runs only.

Review the local manifest first. Replace these example paths with your private files:

```sh
uv run --with pyyaml python scripts/adam_pair.py render \
  --stack /private/stack.json \
  --conversation-env /private/conversation-env.json \
  --runs-env /private/runs-env.json
```

Use the same arguments with `deploy` to install the private pair. This writes only StatefulSet `adam`, ClusterIP Service `adam-private`, and NetworkPolicy `adam-private-ingress` in `hamster-system`. Existing objects must belong to the intended Helm release. The pair runs as UID 10001 with two retained 20 GiB volumes and no mounted service-account token. There is no Runs Service. The helper preserves unrelated resources, including the AX-owned `adam-ingress` NetworkPolicy; Kubernetes policies are additive: the existing AX-owned policy allows Signals-selected pods to reach port 8080. This scoped deployment provisions no Signals grant or credentials; review existing policies and workload identities when evaluating effective access.

Use `attach` with the same arguments to open the prepared public Service explicitly. Attach verifies the reserved address and DNS, active certificate, exact closed edge ownership/specification, actual Secret equality, reviewed StatefulSet and ready Pod images, resolved digests, current revision and owner UID, credential references, mounts, PVC names, placement, security, and private Service selector/port. It then uses a temporary localhost-only port-forward for anonymous session and Eve denial, malformed-cookie and invalid-callback denial, and the exact Google authorization redirect with PKCE. The port-forward is cleaned up on success or failure.

The final public change is an atomic JSON patch that tests the captured Service resource version and closed selector before replacing only that selector. If attach loses its response, inspect `Service/adam` in the explicit kube context before retrying. A selector already pointing to Adam may mean the first patch succeeded; the helper rejects an already-open edge rather than silently reopening or rewriting it. Inspect deployment identity and public authentication before further action.

Opening sign-in does not prove a real Google browser callback, invitation enforcement, or a complete conversation. Perform the invited-user browser canary after attachment, then validate remaining product dependencies before enabling whole-stack readiness. A scoped Adam deployment never flips that readiness flag. Mocked tests establish helper failure boundaries; live authentication and deployed-resource checks are separate evidence.

## Verify the complete browser path

Use an invited person's existing browser session, or the normal Google sign-in
flow at the deployed Adam origin. Do not extract browser cookies, copy tokens
into test commands, or bypass authentication. Google Cloud administration and
credential changes still use CLI tools; testing Adam's own sign-in is a product
check.

1. In a fresh signed-out browser context, check that the sign-in link appears
   and the chat composer is absent. An absent or expired session returns 401;
   a backend outage must still display an unavailable state.
2. Sign in as the invited person and create a chat. Send a harmless controlled
   prompt such as `Reply with exactly ADAM_SMOKE_OK. Do not use tools.` Verify
   the actual assistant reply, then send a follow-up message.
3. Reload the conversation and check that its messages remain available. After
   a repair, inspect the earlier failed conversation and verify that its history
   survives. If its workflow is terminal, keep it read-only and use a new chat
   for the repaired configuration; do not reopen or rewrite the failed run.
4. Sign out, reload while signed out, and check that the composer disappears
   and the Google sign-in link remains available. Complete sign-in again.
   Send another controlled message to exercise the complete callback-to-reply
   path.

Record the deployed source revision and image digests with each result. HTTP
health checks, a model metadata response, mocked browser tests, and a direct
provider reply are useful checks but do not substitute for this browser path.
If any step fails, preserve the conversation, fix the responsible component,
deploy the tested correction, and repeat the affected steps.


## Configure Discovery to submit Delivery work

The scoped pair helper accepts one optional complete group only in the Runs
environment: `ADAM_RUNS_HORDE_BRIDGE_URL`,
`ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON`, and
`ADAM_RUNS_PROJECT_REPOSITORIES_JSON`. It rejects partial groups and continues to
reject Releases/Signals credentials in this scoped install.

Use the exact private HTTPS bridge origin for the configured namespace and
port, such as `https://horde-bridge.hamster-system.svc.cluster.local:8090`.
Tokens form a project-to-credential JSON map, with each credential at least 32
bytes. Approved repositories form an array of objects containing `tenant_id`,
`project_id`, and `repo`. Each path must be an absolute checkout registered with
Delivery in `components.horde.registered_repositories`; it cannot contain parent
traversal. Each project must have a contributor/operator grant and exactly one
configured repository/credential. Duplicate JSON fields and ambiguous project
identifiers are rejected. Repository paths and tokens never become model tool
parameters or inline deployment values.

The helper rejects Delivery settings unless the Runs image source revision is
in its reviewed capability allowlist. That list is empty until the new source
is published and verified; current 0.1.4 images cannot enable this integration.
This helper validation does not prove credential equality with the bridge,
repository access, or a trusted HTTPS connection. Configure the bridge's scoped
grant and TLS listener, provide the client trust chain, and prove access and
certificate denial before rollout. The existing bridge is still a private HTTP
canary. Discovery's user-submission implementation and new images also require
accepted source publication and updated reviewed pins; 0.1.4 remains the live
baseline. Do not present successful rendering as working Run submission.
