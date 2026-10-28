# Thread minion inside OpenShell — ADR 0005 placement slice

The actual System agent (Adam) runs as each managed thread's minion inside its own
persistent OpenShell sandbox. The top-level System MCP bridge stays on the host.
System keeps messages, questions, bindings and suspension receipts in Postgres,
outside sleeping sandboxes. See the umbrella `docs/thread-minion-handoff.md` for
observed results and limits. This is local evidence, not release qualification.

## Boundaries

| Process | Placement | Authority it holds |
| --- | --- | --- |
| Studio/API fixture (`local_team`) | host | Postgres, service secret, lifecycle API |
| Top-level Chief (`system-agent serve`) | host | MCP bridge; service secret; no thread work |
| Lifecycle owner (`system-agent minion-owner`) | host | lifecycle bearer, OpenShell gateway CLI state |
| Minion ingress (`system-agent minion-ingress`) | host | TLS key only; forwards the scoped callback paths |
| Thread minion (`system-minion-entry`) | thread sandbox | one generation's derived key, public CA |

System derives `HMAC-SHA256(service secret, "system-thread-minion:v1:" + binding)`
per provider generation. The sandbox receives only that key. A newer generation
or an acknowledged suspension revokes it. Minion callbacks carry
`x-system-minion-binding`; System verifies the key, conversation, actor, grant
and allowed capabilities. Minion-placed conversations reject service-secret
callbacks, and System never falls back to the host runtime for them.

Lifecycle: `requested → starting → active → suspend_requested → quiesced →
suspending → suspended`, then a delivery records one wake request. The minion
checkpoints and calls `team.suspend`; System observes the finished turn from Adam
history (no inference); the owner acknowledges, stops exactly that sandbox and
records `stopped`. Each wake activates the next System generation; System refuses
stale or concurrent activations, and the owner holds an exclusive lock on its
runtime so a second owner cannot start.

## Run it

`cargo dev` (see `apps/cli/README.md`) builds the images and runs the whole stack,
including the owner and ingress. To run the owner by hand against another stack:

```sh
SYSTEM_MINION_OWNER_TOKEN=<lifecycle bearer> XDG_CONFIG_HOME=… XDG_STATE_HOME=… \
OPENSHELL_LOCAL_TLS_DIR=… system-agent minion-owner --runtime <private dir> \
  --openshell-cli <openshell> --gateway <name> --image sha256:<minion image ID> \
  --policy <thread-minion policy> --workspace-image sha256:<workspace image ID> \
  --workspace-policy <team-workspace policy> --system-url http://127.0.0.1:<studio> \
  --ingress-ca <ingress CA PEM> --ingress-url https://host.docker.internal:<ingress>/
system-agent minion-ingress --certificate <PEM> --key <PEM> --port <ingress> \
  --system-url http://127.0.0.1:<studio>
```

The runtime directory holds `execution.json`, the owner's records
(`owner-state.json`), its credential-free journal (`owner-journal.jsonl`) and
members' Codex sign-ins under `credentials/<member>/`. Use immutable image IDs,
never tags. Images contain `/usr/local/share/system-minion/{source,binary}.sha256`.

Minions use the gateway's `anthropic` provider; the workload never receives the
provider key. `policy.yaml` allows only `/usr/local/bin/system-minion` to reach the
ingress and `api.anthropic.com`. Confirm with `openshell policy get NAME --full -o json`.

## Exercise it

Connect a client to Chief's MCP endpoint with a fixture grant, then: create and
share a thread, `team.start` with instructions, and watch the owner journal record
created/ready/stopped. Both members read `team.get` while the sandbox is `Stopped`
(no wake, no model call). Answer a recorded question with `team.answer`; the owner
wakes the next generation and the same Adam session continues, then suspends.

Inspect without waking: `team.get`; `openshell sandbox get tm-…`; the owner's
`owner-journal.jsonl`; and read-only SQL on `team_minion_environments`,
`team_minion_bindings` and `team_minion_suspensions` in the candidate schema.
Private Adam history lives in the sleeping sandbox; a transcript read returns
unavailable rather than waking it. The lifecycle contract itself is covered by
`team_work::minion_tests` (run with `TEST_DATABASE_URL`).

## Coding subscriptions and the team workspace (ADR 0006)

Members connect their own Claude Code or Codex sign-in in Studio (Settings,
Coding subscriptions). Threads a member starts get that member's `claude-sub-…`
provider; a Codex sign-in is uploaded once into the first generation, since Codex
refreshes its own tokens.

The owner also places one Chief workspace per project after the lifecycle action
`workspace_ensure {projectId}`. Members talk to Chief with `conversations.create`
and `conversations.message`; Chief delegates delivery with `system_team_delegate`.
A workspace whose agent stops serving is recorded `workspace_lost` and booted in
place as its next generation; drafts restore from checkpoints after replacement.

## Not covered here

The owner drives OpenShell through its CLI against one local gateway. Hosted
placement through the tenant `sandbox-access` service, and the single-template
guest image it requires, are not yet implemented. Recipient inbox acknowledgement
and crash-after-send recovery, external channels and Studio acceptance are unrun.
Committed-runtime observations from minions stay in the sandbox spool because
minions have no broker authority.
