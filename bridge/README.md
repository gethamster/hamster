# Horde bridge

The bridge provides a private HTTP boundary for Adam while Horde keeps its Unix-socket daemon. It exposes only the allowlisted project operations at `POST /v1/projects/{project_id}/operations/{operation}` and checks a per-project bearer token before invoking the project-bound Horde CLI. The token never appears in a URL, log, or Horde arguments. `GET /healthz` checks the shared `/data/daemon.sock`.

Mount a Secret file as `HORDE_BRIDGE_CONFIG` with a JSON object such as:

```json
{"projects":[{"project_id":"example","token_sha256":"<64 lowercase hex characters>"}]}
```

Hash a randomly generated token with SHA-256 before placing it in the file; give the raw token only to Adam through its own Secret. Set `HORDE_BRIDGE_LISTEN=0.0.0.0:8090` inside the private Kubernetes Service and run the bridge as UID 10001 beside Horde with the same `/data` volume. The network policy must admit only Adam to port 8090. The image build requires a pinned `HORDE_IMAGE` argument so the bridge uses the matching Horde CLI. The bridge does not expose Horde's administrator operations or make Horde safe to put on a public network.
