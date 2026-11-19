# Identity and transport

[Runtime authorization](authorization.md) owns the current principal and
permission model. Studio owns human identities, membership, shared objects,
reviews, and durable decisions. Adam executes the native System application;
System's lifecycle owner manages its OpenShell environments. Sandbox access,
preview transport, and model inference retain separate service identities.

## Current interfaces

| Connection | Authority and responsibility |
| --- | --- |
| Person to Studio | Authenticated session, current membership, resource permissions, and CSRF checks |
| Studio to native System agent | Installation-bound principal and exact organization, conversation, application revision, and session ownership |
| Native agent to Studio tools | Verified service identity plus scoped operation proof; Studio rechecks current authorization |
| System lifecycle owner to OpenShell | Owner-held provider credentials and generation-bound workspace/thread identity |
| Agent to sandbox access | Authenticated scoped session, immutable sandbox identity, operator-bounded network policy |
| Preview client to sandbox preview | Authorized preview/session binding; transport does not grant workspace access |
| Agent to model broker | Authorized model route and credential owner; credentials stay outside workloads |
| Studio to Releases and Signals | Private scoped service access; signed release decisions remain separate from transport credentials |

See the [agent contract](../apps/agent/docs/contracts.md),
[thread lifecycle](../apps/studio/server/examples/THREAD_MINION.md), and
[OpenShell network contract](deployment-profiles.md#explicit-public-tcp-sandbox-networking).
A shared executable never merges these authorities.

## Password refusals

The identity service checks new passwords against the identity organization's
complexity policy. Studio maps its five complexity rules' creation (`COMMA-`) and
password-setting (`DOMAIN-`) error identifiers to HTTP 400 with
`code: "password_policy"` and the existing rule sentence. Password forms show
that sentence at the password field and retain the value for correction. Other
identity refusals keep their existing response.

Studio reads the policy for the page's requirements hint, not before password
writes. The identity service checks emailed reset codes without consuming them,
then checks complexity before recording the password change. Recovery and private
invitation links therefore remain usable after a complexity refusal.

## Authenticator code refusals

Studio maps the identity service's `EVENT-8isk2` refusal to HTTP 400 with
`code: "authenticator_code"` for both TOTP enrollment and session verification.
The sign-in form shows “The sign-in credentials or authenticator code are
incorrect.” at the authenticator code field, focuses and selects the code, and
clears the refusal on editing or another submission. Replayed codes, locked
accounts and other identity refusals retain their existing behavior.

## Durable operations

Derive callers from verified credentials. Tenant and project fields select a
resource; they do not confer permission. Preserve operation IDs, exact request
bytes, event cursors, actor provenance, and resource versions through retries.
An interrupted mutation may have committed: reconcile the owning receipt before
resubmitting. A request ID correlates attempts and does not replace a durable
operation ID. Keep tokens, source diagnostics, and private user data out of logs
and model-visible arguments.

Transport security does not replace authorization. Keep internal APIs private,
use the selected service's authenticated transport, bound request sizes and
timeouts, and verify revocation at the owning operation. A healthy endpoint is
not evidence of tenant isolation or successful user work.

An operator-owned service identity file may set `issuer_transport_origin` to one
of two origins:

- An HTTP origin on a literal loopback IP, such as `http://127.0.0.1:17314`, when
  the issuer runs on the same host or pod.
- An HTTPS origin whose host is a Kubernetes Service name ending in
  `.svc.cluster.local`, such as
  `https://studio-internal.team-<tenant>.svc.cluster.local`. TLS verifies the
  listener against a configured CA (see below). Requests use HTTP/1.1 only, so the
  `Host` header names the public issuer.

Discovery, JWKS, token grants, and introspection use that listener with the public
issuer's `Host`, `X-Forwarded-Host`, and `X-Forwarded-Proto` headers. The listener
must be the installation's trusted identity service. Paths, credentials, queries,
fragments, port 0, plain HTTP to any host that is not a loopback IP, and HTTPS to
any other host are rejected in this setting. The public `issuer`, discovered
endpoint origins, token signatures, audiences, subjects, lifetimes, and live
revocation checks retain their existing validation. Without this setting,
requests use the public issuer's origin. For the origin in the file, TLS trusts the
file's `issuer_ca_file` and the built-in public roots.

On a Standalone installation the identity launcher
([`run.py`](../apps/studio/deploy/identity/run.py)) writes this setting. When it runs
the native identity service for a public HTTPS issuer, each service identity file it
writes names the identity service's loopback listener, such as
`http://127.0.0.1:17314`. Studio, the agent and thread owner, sandbox access and
sandbox preview load those files, so their token, key and introspection requests stay
on the host. They do not depend on the public route (DNS, the edge proxy, and back to
the host) to reach their own identity service. The files change when the identity
service starts, and a service reads its file when it starts. A loopback issuer and a
container installation keep the issuer address. Sandbox access also verifies a
registered token on that listener when the token's issuer is the issuer of its own
policy identity and that identity has a loopback origin, from its file or from
`SYSTEM_ISSUER_TRANSPORT_ORIGIN`. The OpenShell gateway does
not use the files: it reads the issuer from its own configuration and reaches it at
the public address.

On hosted Kubernetes, each tenant's `studio-internal` Service sends port 443 to the
`studio-proxy` TLS listener (8443). That listener sends the identity routes to the
tenant's identity service when the `Host` header is the public tenant host. Its
certificate has the `studio-internal` Service name and the platform internal CA
(`platform-ca`) signs it. A process in the cluster that uses this origin does not
depend on the public route (Cloudflare, the load balancer, and back into the
cluster) to reach its own tenant's identity service. A NetworkPolicy must let the
process reach the Studio pod on port 8443.

Studio can run that proxy itself, so the pod needs no `studio-proxy` container.
The Studio image sets `STUDIO_PROXY_PROGRAM` to its nginx. Where `STUDIO_PROXY_LISTEN`
is also set, Studio writes the proxy configuration from its own settings and starts
nginx as a child process. It starts nginx again when nginx stops.

| Setting | Effect |
| --- | --- |
| `STUDIO_PROXY_LISTEN` | The plain listener, such as `0.0.0.0:8081`. It refuses `/internal`. |
| `STUDIO_PROXY_TLS_LISTEN`, `STUDIO_PROXY_TLS_CERT`, `STUDIO_PROXY_TLS_KEY` | The private TLS listener and its certificate files. Set all three or none. |
| `STUDIO_PROXY_IDENTITY_UPSTREAM` | The identity service, such as `http://tenant-identity.<namespace>.svc.cluster.local:8080`. Both listeners send the identity routes there and refuse its administration APIs. |
| `STUDIO_SANDBOX_PREVIEW_UPSTREAM` | The preview service for `/sandbox-previews` on the plain listener. While it is unset, that path answers 404. |
| `STUDIO_PROXY_TRUSTED_PROXIES` | Every proxy that appends to `X-Forwarded-For` before the plain listener, as addresses or ranges separated by commas, such as `10.0.0.0/8,192.0.2.0/24,2001:db8::/32,198.51.100.7`. The plain listener takes the client address from that header, and Studio's request limits count it. While it is unset, the client address is whoever connects. |

Every other path goes to Studio with the host from `STUDIO_PUBLIC_ORIGIN`. Where Our
Git is on (`STUDIO_GIT_AUTH_URL`), the plain listener also streams `/git/`. A setting
that Studio cannot use stops Studio at start.

Studio also reads the same origin from `STUDIO_ISSUER_TRANSPORT_ORIGIN`, under the same
rules, when its file names none. Use the variable when an earlier Studio release reads
the same file: that release refuses a file with a key it does not know, and ignores a
variable it does not know. On hosted Kubernetes the origin is the `studio-proxy`
sidecar, so Studio's token checks do not leave its pod's network path to the tenant's
identity service.

The agent binary (the delivery thread owner, the native runtime and their OpenShell
calls) reads the origin from `SYSTEM_ISSUER_TRANSPORT_ORIGIN`, under the same rules,
when its identity file names none. `SYSTEM_ISSUER_TRANSPORT_CA_FILE` names the PEM CA
certificate for an HTTPS origin. The CA file is public, so it may be a shared,
world-readable mount such as the `platform-ca` ConfigMap at `/etc/platform/ca.crt`.
An earlier agent release ignores both variables and uses the public route. For a
tenant's thread owner, set:

```text
SYSTEM_ISSUER_TRANSPORT_ORIGIN=https://studio-internal.<team namespace>.svc.cluster.local
SYSTEM_ISSUER_TRANSPORT_CA_FILE=/etc/platform/ca.crt
```

Sandbox access reads `SYSTEM_ISSUER_TRANSPORT_ORIGIN` and
`SYSTEM_ISSUER_TRANSPORT_CA_FILE` for its own service identities, under the same rules.
A Standalone installer sets the origin to the identity service's loopback listener for
the agent, the thread owner and sandbox access (and `STUDIO_ISSUER_TRANSPORT_ORIGIN` for
Studio), so the setting does not wait for a new identity launcher. An earlier sandbox
access release ignores both variables.

Sandbox access verifies each tenant's tokens against that tenant's issuer. Its
configuration may set `tenant_issuer_transport_origin_template` to an HTTPS origin
with one `{team_namespace}` placeholder, such as
`https://studio-internal.{team_namespace}.svc.cluster.local`. TLS to it trusts
the tenant's enrolled Studio CA (not `private_ca_file`), and a failed in-cluster
route falls back to the public issuer address. `tenant_issuer_transport_namespaces`
limits the route to listed team namespaces. Sandbox access refuses a configuration key it does not know, so
deploy the release that reads this key before the configuration that sets it.

## Retained integrations

The [project-scoped Run bridge](../delivery/README.md) and
[versioned Run contracts](../contracts/v1/README.md) remain callable for existing
workflows. They preserve their own checkpoint signing domains, branch refs, and
opaque operation IDs. Their presence does not make Horde an execution dependency
of the native System application. Never redirect those requests to another
executor merely by changing a URL or renaming a service.

[Signals storage and observation](observability.md) remains independent from
product authorization. An operator telemetry credential is not an agent grant.
