# Sandbox credential relay

This private OpenShell credential driver lets the normal gateway resolve runtime
credentials from the existing Docker gateway without duplicating OAuth refresh
state. Only the primary gateway stores secret material and performs refreshes.

The driver listens on a mode-0600 Unix socket in an operator-owned private
directory. Its state directory contains immutable provider/workspace/key
references and local revocation markers. `StoreCredential` accepts only the
literal `openshell:shared-credential`; real secret values are rejected. Deletes
revoke the local reference and never delete the primary provider.

`ResolveCredentials` calls the primary gateway's operator-mTLS
`GetProviderCredentials` API with an exact named workspace, provider, selected
keys, and a bounded minimum lifetime. A missing, expired, revoked, mismatched, or
unsupported key fails the whole batch. The primary API does not export refresh
material, broker-only credentials, or token-grant credentials. Those unsupported
profiles fail closed rather than falling back to local storage or a second
refresh loop.

Set `SANDBOX_CREDENTIAL_RELAY_CONFIG` to the path of an operator-owned JSON file:

```json
{
  "socket": "/run/standalone-credential-relay/driver.sock",
  "state_dir": "/var/lib/system/credential-relay",
  "primary_endpoint": "https://127.0.0.1:29670",
  "ca_file": "/etc/system-runtime/tls/ca.crt",
  "client_cert_file": "/etc/system-runtime/tls/operator.crt",
  "client_key_file": "/etc/system-runtime/tls/operator.key",
  "minimum_remaining_lifetime_seconds": 300
}
```

Configure only the normal gateway with:

```toml
[openshell.gateway]
credential_drivers = ["sandbox-credential-relay"]

[openshell.credential_drivers.sandbox-credential-relay]
transport = "uds"
socket_path = "/run/standalone-credential-relay/driver.sock"
```

The copied protocol files retain their upstream identities and licenses.
`proto/UPSTREAM.json` records the exact source revision and SHA-256 hashes;
`build.rs` verifies them before generating bindings.
