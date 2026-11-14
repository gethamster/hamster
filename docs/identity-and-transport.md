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

An operator-owned service identity file may set `issuer_transport_origin` to an
HTTP origin on a literal loopback IP, such as `http://127.0.0.1:17314`, when the
issuer runs on the same host. Discovery, JWKS, token grants, and introspection use
that listener with the public issuer's `Host`, `X-Forwarded-Host`, and
`X-Forwarded-Proto` headers. The listener must be the installation's trusted
identity service. Paths, credentials, queries, fragments, and non-loopback
destinations are rejected in this setting. The public `issuer`, discovered
endpoint origins, token signatures, audiences, subjects, lifetimes, and live
revocation checks retain their existing validation. Without this setting,
requests use the public issuer's origin.

Studio also reads the same origin from `STUDIO_ISSUER_TRANSPORT_ORIGIN`, under the same
rules, when its file names none. Use the variable when an earlier Studio release reads
the same file: that release refuses a file with a key it does not know, and ignores a
variable it does not know. On hosted Kubernetes the origin is the `studio-proxy`
sidecar, so Studio's token checks do not leave its pod's network path to the tenant's
identity service.

## Retained integrations

The [project-scoped Run bridge](../delivery/README.md) and
[versioned Run contracts](../contracts/v1/README.md) remain callable for existing
workflows. They preserve their own checkpoint signing domains, branch refs, and
opaque operation IDs. Their presence does not make Horde an execution dependency
of the native System application. Never redirect those requests to another
executor merely by changing a URL or renaming a service.

[Signals storage and observation](observability.md) remains independent from
product authorization. An operator telemetry credential is not an agent grant.
