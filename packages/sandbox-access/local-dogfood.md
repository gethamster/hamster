# Local System backend qualification

The ignored Rust test `local_dogfood::serve_real_gateway` serves the production
sandbox-access router over verified loopback TLS and seeds a real
OpenShell gateway through a separate operator mTLS identity. The ordinary System
backend still supplies its tenant credential and authenticated context to the
production proxy; that proxy mints scoped JWTs validated by the gateway. OpenShell
commands, files, preview forwarding and Kata execution are never mocked.

Only the owning Studio authorization endpoint is a test fixture. It checks the
tenant credential, actor, organization, conversation, project, operation UUID,
action and one bound sandbox name. This proves the System transport/runtime
chain. It does not qualify Google provisioning or real provider/Studio login.
Those remain separate product acceptance gates.

Prepare a fresh private configuration file (`0600`) containing:

```json
{
  "root": "/absolute/private/new-dogfood-run",
  "listen": "127.0.0.1:38455",
  "gateway_endpoint": "https://127.0.0.1:29670",
  "gateway_ca_file": "/absolute/private/ca.crt",
  "operator_certificate_file": "/absolute/private/operator.crt",
  "operator_key_file": "/absolute/private/operator.key",
  "tls_certificate_file": "/absolute/private/server.crt",
  "tls_key_file": "/absolute/private/server.key",
  "sandbox_image": "registry.example/qualified-guest@sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGEST"
}
```

The root must not exist; its parent must exist. The operator certificate must be
signed by the gateway client CA with `OU=operator` and clientAuth usage. The TLS
certificate must cover the fixture's numeric loopback address and chain to
`gateway_ca_file`. Use the operator-selected local 1 CPU/2 GiB runtime and the
exact qualified guest digest, including the Rust `kata-workspace` helper.

For the normal-to-Docker gate, also set `standard_gateway_endpoint` and
`standard_sandbox_image` to the distinct loopback TLS gateway and pinned normal
image. The fixture enrolls both gateways and records both workload versions in
the consumer environment. New sessions start on the normal gateway. The
fixture permits one source and only the promotion name derived from that
source's real gateway UUID; unrelated sandbox names remain denied.

For managed-network qualification, add optional absolute `network_profile_file`
to the fixture JSON. It uses the same bounded version-one profile as production
access and the native agent. The fixture writes its digest-bound managed
selection and profile path into the existing private consumer receipt. The
ordinary live consumer then additionally downloads an npm dependency, builds
and runs a Docker image with npm installation, denies an unlisted destination,
and revokes an established public stream through a loaded SDK deny-all update.
The operator profile must cover the Docker Hub authentication/redirect endpoints,
`registry.npmjs.org:443`, and `cloud-images.ubuntu.com:443` for this explicit gate.
These endpoints are qualification inputs, not an automatic production allowance.

The separate ignored test
`openshell::tests::live_tests::network::live_initial_deny_all_cannot_gain_operator_network_capability`
requires that operator profile but selects explicit initial deny-all. It checks
both rejected SDK widening and actual denied dependency traffic. Run each live
test against a fresh fixture enrollment and restart the local gateway between
issuer instances. The fixture binds one source and its exact promotion
destination; it must not permit unrelated sessions merely to reuse one process.

For EC operator identities, generate named-curve P-256 PKCS8 keys explicitly
(`ec_param_enc:named_curve`) and sign the certificate with SHA-256. LibreSSL's
explicit-parameter EC default is rejected by the actual Rust TLS provider even
inside a PKCS8 wrapper. The fixture validates key support before starting its
listener, so a local key encoding error cannot masquerade as a gateway outage.

Inside a fresh private fixture directory, issue the operator identity with:

```sh
umask 077
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 \
  -pkeyopt ec_param_enc:named_curve -out operator.key
openssl req -new -sha256 -key operator.key \
  -subj '/CN=local-dogfood-operator/OU=operator' -out operator.csr
cat > operator.ext <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth
EOF
openssl x509 -req -sha256 -in operator.csr \
  -CA /absolute/private/ca.crt -CAkey /absolute/private/ca.key \
  -CAserial operator-ca.srl -CAcreateserial -days 2 \
  -extfile operator.ext -out operator.crt
openssl verify -CAfile /absolute/private/ca.crt operator.crt
```

`genpkey` writes the named-curve private key in PKCS8 format. Keep these files
private; neither a private key nor a bearer token belongs in validation output.

Start the fixture first:

```sh
SANDBOX_DOGFOOD_CONFIG=/absolute/private/fixture.json \
cargo test --manifest-path packages/sandbox-access/Cargo.toml --locked --lib \
  local_dogfood::serve_real_gateway -- --ignored --exact --nocapture --test-threads=1
```

After the public `issuer-ready` event, start the real adapter and gateway. Keep
gateway TLS enabled and configure it to trust the fixture's public CA using
`SSL_CERT_FILE`. Select the real external compute driver and use these gateway
authentication arguments:

```text
--enable-operator-auth true
--enable-mtls-auth false
--oidc-issuer https://127.0.0.1:38455
--oidc-audience openshell-cli
--oidc-roles-claim realm_access.roles
--oidc-user-role openshell-user
--oidc-scopes-claim scope
--grpc-rate-limit-requests 600
--grpc-rate-limit-window-seconds 60
```

The fixture retries operator enrollment for at most two minutes. It creates the
owned `local-dogfood` workspace and uses the production membership helper to
add and verify `tenant:local-dogfood` as Workspace User. When
`network_profile_file` is configured, that helper also enrolls
`tenant:local-dogfood:network-policy` as Workspace Admin in this workspace. The
ordinary tenant remains a User; only validated scoped policy updates receive
the broker subject's `config:write` JWT. The helper rejects unexpected subjects
or roles and verifies the complete membership set on every enrollment retry.

The fixture creates the `system-agent` template through real gateway APIs,
using production immutable template verification with the local resource
profile. It then publishes the production
access binding and writes `root/consumer-env.json` mode `0600`. That receipt
contains the private tenant credential and all System configuration, including
the observed template resource version and authenticated session options. Load
its JSON values directly into the consumer process environment; do not print,
source, commit or turn the receipt into shell command text.

Run the real consumer gate with that environment:

```sh
cargo test --manifest-path apps/agent/Cargo.toml --locked --lib \
  openshell::tests::live_tests::live_system_backend_uses_real_gateway_and_kata \
  -- --ignored --exact --nocapture --test-threads=1
```

The consumer owns sandbox lifecycle and deletion. Creating `root/revoked`
causes the fixture to deny authorization; the production access proxy rechecks
live streams every second. Remove only that test-owned marker to restore access
for explicit cleanup. Create `root/stop` after deleting the sandbox to terminate
the fixture and write private authorization counts to
`root/authority-evidence.json`. The fixture otherwise expires after 30 minutes.
Keep PKI and receipts private and retain only nonsecret validation evidence.
