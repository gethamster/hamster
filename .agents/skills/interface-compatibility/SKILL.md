---
name: interface-compatibility
description: >-
  Use whenever a System change alters what one separately released component
  sends to or accepts from another: a route, request or response field, header,
  gRPC method, tool or operation the other side relies on, a file layout an
  image offers the agent, or a new call between two components. Studio, the
  agent and thread owner, sandbox access, the model broker, sandbox preview,
  thread images, OpenShell and Signals release one at a time and run in mixed
  versions, so the provider must serve the old and the new form, and
  `contracts/interfaces.json` must say so before a consumer depends on it.
metadata:
  audience: "contributors"
---

# Interface compatibility

Each component releases alone, one target at a time. A Studio from today runs
beside an agent, a sandbox access and thread images from earlier releases. On
hosted Kubernetes the shared sandbox access follows general-release while a tenant's
Studio can be on an earlier track. An interface change that needs both sides at once
breaks every installation that has only one of them. On 2026-11-09 Studio began to
rely on a `repository_checkout` agent tool that no published thread image had, and
threads started without repositories.

So every interface change is expand/contract, and
[`contracts/interfaces.json`](../../../contracts/interfaces.json) records it.

## When this applies

Check your diff for a change to anything that crosses between two of these
components: `studio`, `agent` (the harness, the thread owner and the agent in a
sandbox), `sandbox-access`, `model-broker`, `sandbox-preview`, `delivery-threads`
(the thread and workspace images), `openshell`, `signals`, `zitadel`.

- A route, method, header, or request or response field is added, renamed, removed,
  or changes meaning.
- One side starts to rely on behaviour the other side must have: a tool, an
  operation, a start step, a file path, an environment variable.
- A new call between two components.

A change inside one component does not apply. A field that every released consumer
already ignores and no consumer needs does not apply.

## The declaration

For each interface the file names the provider, the range of levels it serves, and
the one level each consumer speaks:

```json
"agent-harness": {
  "summary": "what crosses this edge",
  "provider": "agent",
  "serves": {"min": 1, "max": 1},
  "consumers": {"studio": {"speaks": 1}}
}
```

A level is a whole number that names one form of the interface. A release set is
compatible when every consumer's `speaks` is inside its provider's `serves`.
Release assembly reads this file at each component's pinned source commit, so a
level must describe the code of the commit that declares it.

`serves` is present only for a provider this repository builds. OpenShell, Signals
and the identity build declare their own ranges in their repositories.

## The rule: add first, remove one release later

Make one interface change in three separate changes. Each one ships alone.

1. **Expand (provider).** The provider accepts the new form and still accepts the
   old one. Raise `serves.max` by one. Leave `min` and every `speaks` unchanged.
2. **Move (consumer).** After a release with that provider is published on every
   track and target the consumer ships to, the consumer sends the new form. Raise
   its `speaks`.
3. **Contract (provider).** One release after every consumer has moved, the provider
   drops the old form. Raise `serves.min`.

Never do these in one change:

- Raise `min` and `max` of one interface together.
- Raise a `speaks` in the change that raises its provider's `max`.
- Raise `min` above a level a consumer still speaks.
- Lower a level, or change an interface's provider. Declare a new interface instead.

A new interface follows the same order. First the provider adds it at
`{"min": 1, "max": 1}` with no consumers. A consumer declares `speaks` in a later
change.

`python3 contracts/check_interfaces.py` checks these rules against `origin/main`, and
`scripts/check.sh` runs it. It cannot see what is published. Release assembly does:
a consumer that speaks a level its pinned provider does not serve is reported, and
when the gate holds, that consumer's release waits until the provider's release is
published. A change that follows the three steps never waits.

## How to make the change

1. Find the interface in `contracts/interfaces.json` by its provider and consumer. If
   the call is new, add an interface (provider change first).
2. Write the provider so that it serves both forms. Typical ways: accept an optional
   field, keep the old route beside the new one, select behaviour from a field or
   header the new consumer sends.
3. Raise the level in the same commit as the code it describes. Say in the commit
   message which interface and level changed and what the level means.
4. The sandbox contract has two older files that release tooling still reads. Keep
   `sandboxes/environments/contract` equal to the `sandbox-contract` `serves.max` and
   `apps/agent/sandbox/contract` equal to the agent's `speaks`.
5. When the provider is in another repository (OpenShell, Signals, identity), land and
   publish its change there first. Then raise `speaks` here.

## Every deployment model

The rule holds for Standalone installs and for hosted Kubernetes tenants. Hosted has
providers that the tenant's release does not choose: the shared sandbox access follows
general-release, and the shared model broker and OpenShell gateway are pinned by an
operator. A consumer level that needs a newer one of these waits until it is rolled
out there. Plan step 2 for the slowest of them.

## Verify

- Run `python3 contracts/check_interfaces.py`.
- Prove the mixed pair, not only the new pair: the new provider with the old consumer
  (step 1), and the new consumer with the oldest provider that `serves` still allows
  (step 2). Use the affected component's tests, or a `cargo dev` stack with one side
  held at the earlier build.
