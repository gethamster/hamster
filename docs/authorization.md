# Runtime authorization

Zitadel is the identity authority. System owns resource grants. OpenShell enforces
sandbox transport, workspace membership and execution policy. Local, self-hosted
and hosted installations use the same verification and grant code; their issuer,
endpoints, trust roots and registered principals are installation configuration.

## Principals and credentials

A principal is the exact `(issuer, subject)` pair verified from a token. Email,
login name, tenant ID, session ID and sandbox generation are not principal IDs.
An OAuth client ID is a credential identifier and may differ from its subject.

| Actor | Lifetime | Authority |
| --- | --- | --- |
| Person | Existing Zitadel account | Explicit System organization and resource grants |
| Discovery agent | Project workspace | Current workspace grant and execution generation |
| Delivery agent | Work thread | Current work grant and execution generation |
| Runtime service | Installation | Assigned runtime callbacks and workspace operations |
| Sandbox owner | Installation | Lifecycle operations and issuance for live bindings |
| Policy service | Installation | Constrained workspace policy updates after System authorization |

System reserves an agent principal before creating it in Zitadel. Retries resolve
the same reservation. A missing or disabled established principal fails closed;
it is not silently recreated. A new sandbox generation retains the agent's
principal and receives new execution authority.

Internal access tokens use Ed25519 signatures, explicit issuer and audience,
`iat`, `exp` and `jti`, and a maximum lifetime of five minutes. Receivers verify
signature and claims before using the principal. System also checks active token
status with Zitadel and current database grants. A live-binding token is recorded
against its exact agent, binding and generation; the same stable principal cannot
use a token from an old generation against a new one.

The provisioning signing credential and renewable service credentials stay in
private host files. They never enter an agent workspace, tool arguments or guest
environment. Service clients reread renewal credentials when obtaining a new
token. Tokens and secrets are omitted from logs and ordinary debug output.

## Discovery, delivery and knowledge

Discovery and Delivery agents work in OpenShell sandboxes. System remains the
owner of project state, work ordering, accepted results and knowledge. A handoff
creates or updates durable work in System, with the initiating actor and resource
IDs. It does not transfer Discovery's credential to Delivery.

```mermaid
sequenceDiagram
    participant D as Discovery sandbox
    participant G as OpenShell gateway
    participant H as Trusted sandbox owner
    participant S as System
    participant L as Delivery sandbox
    D->>G: Scoped callback through the service forward
    G->>H: Callback on the authenticated forward
    H->>S: Agent token + live binding + operation
    S->>S: Verify principal, generation and resource grant
    S->>S: Record work and assign Delivery principal
    H->>G: Start or wake the assigned execution
    G->>L: Deliver assigned work
    L->>G: Result callback
    G->>H: Callback on the authenticated forward
    H->>S: Delivery token + live binding + result
    S->>S: Validate and persist result under the actor
```

The guest talks to its loopback relay. The owner polls that relay through an
OpenShell service forward, attaches the token for the recorded live agent and
forwards only an allowlisted System callback. Guest input cannot select the
System origin, acquire host credentials or call the token-issuance endpoint.
System returns results through the same bounded path. Durable results enter team
knowledge through System's existing result and acceptance operations; a sandbox
filesystem is not the team's knowledge store.

## Hosted issuer federation

Hosted tenants currently own separate Zitadel instances. Stock OpenShell 0.1.6
accepts Ed25519 tokens but configures one OIDC issuer. Passing a token from another
tenant issuer unchanged therefore requires an explicit federation extension.
Giving every tenant the same signing key or rewriting subjects would erase the
identity boundary.

The federation contract must admit only operator-registered issuers, audiences
and principals. A token's unverified issuer can select an existing registration;
it cannot cause discovery or network access to an arbitrary URL. The gateway's
workspace key must include both issuer and subject, so identical subjects from
different installations cannot collide. Membership changes retain the original
principal pair in System and use its deterministic gateway representation.

Only the configured policy service can receive workspace administration, and
that service still requires the caller's live System grant and the operator's
network ceiling before changing policy. No federated tenant receives a global
administrator role. Missing registrations, stale authorization or unavailable
verification fail closed.

## Verification and cutover

The candidate has been exercised against two independent local Zitadel instances
and the federated OpenShell gateway. Equal subject names received separate workspace
identities: each issuer could read its own workspace and was denied the other.
Service authentication, Ed25519 verification, agent subject preservation and
rejection of forged signatures also passed. A live revocation probe
confirmed that disabling the principal makes its token inactive.

Deployment consumers, the complete sandbox callback round trip and removal of
remaining shared session assertions must pass before
this candidate is described as a completed authorization cutover. Existing
installations are not upgraded by merging these source changes alone.
