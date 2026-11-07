# Ordered team message delivery fixture

Studio owns the durable delivery sequence outside sleeping OpenShell environments.
The isolated database probe exercises that ordering and its authorization boundary;
it does not make model calls or qualify a provider, full sandbox lifecycle, or
external channel.

## Run the isolated probe

Build and run through `run_team_delivery_check.py` with an existing private
foundation runtime and a fresh log path:

```sh
python3 apps/studio/server/examples/run_team_delivery_check.py \
  --foundation-runtime /private/path/foundation-runtime \
  --log /private/path/team-delivery-check.log
```

The helper creates an isolated schema, runs the real migrations and checks,
and drops that schema. It does not migrate a separate populated team fixture.
Select the installed host toolchain normally.

## Owning operations

`team.get` with `threadId` returns delivery IDs, sequence, state, attempts, and
bounded failure metadata. Reading it does not invoke a model or wake a sandbox.
`team.retry` requires the authorized thread, exhausted delivery ID, and a stable
operation ID. It queues the same immutable delivery and rechecks current authority.
Replay preserves its budget; changing the target or grant conflicts. Session or
authority blocks require reconciliation, not a retry with a fresh identity.
`team.stop` requires the thread, a stable operation ID and `execute` on the thread
(not the owner's grant). It ends the work for good (`stopped`): unsent deliveries are
withdrawn, the environment is retired, and no message, answer, retry or completion
moves it again. Stopping stopped work replays; completed work conflicts.

Migration 0035 introduced durable ordering. Outstanding earlier messages without
an original cursor remain blocked as `legacy_order_unverified`; reconcile their
owning conversation receipts and intended order instead of resetting them.
Delivered historical receipts remain unchanged.

A complete qualification also needs sender/recipient crashes, inbox acknowledgement,
revocation, external replies, and sleeping-environment recovery. Preserve each
session, sandbox, work, and delivery identity. The native runtime's service signing
secret must never be copied into a thread sandbox.
