# Ordered delivery checkpoint under ADR 0005

This is the first messaging hardening slice after the host-based alignment trial.
It does not qualify an in-sandbox minion, coding session or external message route.
The top-level MCP/Adam bridge and the existing filesystem/acceptance path remain.
System owns delivery state outside sleeping sandboxes.

## Repeat the isolated database probe

Use the existing local PostgreSQL service. The helper reads its private connection
configuration without printing it, creates a unique schema, executes the real
migrations, checks the delivery contract and drops that schema. No model is called.
It does not migrate or restart the retained alignment demo.

```sh
SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk \
python3 apps/studio/server/examples/run_team_delivery_check.py \
  --foundation-runtime /tmp/supabuild-local-foundation-runtime \
  --log /tmp/supabuild-delivery-check-new.log
```

Use a fresh log path each time. SDKROOT is specific to the recorded macOS host;
other hosts should select their installed compiler SDK normally.

The test proves ordered selection across two database connections, independent
thread progress, rollback/reclaim before admission, delayed/blocked predecessors,
five-attempt exhaustion, authorized recovery, changed retry identity conflicts,
retry replay without refilling the budget, denial for an unprivileged member,
wrong scope and revoked grant, and progress metadata without message bodies.
Rollback/reclaim is a database-boundary probe, not a process-crash or model proof.

## Connected operation after deploying this candidate locally

`system_workflow` exposes `team.get` with `threadId`. Its `deliveries` projection
contains only ID, sequence, state, attempts and a bounded failure code. It neither
calls Adam nor wakes a sandbox. Studio shows exhausted delivery status.

An authorized connected teammate can call `team.retry` with `threadId`,
`deliveryId` and a new stable `operationId`. Only `exhausted` deliveries qualify.
It queues the same immutable delivery; the worker rechecks the owner and sender's
current authority before admission. Retrying that operation ID returns current
stored status without resetting the retry budget. Reusing it for another delivery
or grant conflicts. Authority/session blocks require reconciliation, not retry.
This operation's actual-client walkthrough remains unrun for this new candidate.

## Upgrade and remaining gates

Migration 0035 gives new submissions a durable sequence. Existing submissions
have no original admission cursor. Outstanding legacy messages are marked blocked
with `legacy_order_unverified`; do not reset them automatically. Reconcile their
owning conversation receipts and intended order separately. Delivered historical
receipts are retained. Migration takes a normal schema lock; plan a local stopped
writer boundary when upgrading a fixture.

MSG-01 remains unrun as a complete scenario: sender/recipient process crashes,
recipient inbox/acknowledgement, external channel reply, delayed route revocation
and sleeping-minion wake need integrated proof. ALIGN-01/TEAM-01 must be rerun for
the ADR 0005 placement. MINION-01 and BUILD-01 remain unrun. The next slice runs the
Adam minion inside the prepared OpenShell thread environment with scoped product
access and an external lifecycle owner, retaining distinct session/sandbox/work IDs.
Do not copy the host Chief's service signing secret into that sandbox.
