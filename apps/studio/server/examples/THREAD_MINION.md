# Thread delivery inside OpenShell

The `system-agent` executable runs the Delivery role for each managed thread
inside its own persistent OpenShell sandbox. The top-level System MCP bridge stays on the host.
System keeps messages, questions, bindings and suspension receipts in Postgres,
outside sleeping sandboxes. See the [agent integration contract](../../../../docs/agent-integrations.md)
for the current runtime boundary. This example describes local placement, not release qualification.

## Boundaries

| Process | Placement | Authority it holds |
| --- | --- | --- |
| Studio/API fixture (`local_team`) | host | System grants and identity provisioning |
| Top-level Chief (`system-agent serve`) | host | MCP bridge and renewable runtime identity |
| Lifecycle owner (`system-agent minion-owner`) | host | Renewable owner identity and OpenShell CLI state |
| Callback relay (`system-agent system-relay`) | sandbox loopback | Bounded callback queue; no host credential |
| Delivery role (`system-agent` through the `system-minion-entry` shell launcher) | thread sandbox | One generation's session context |

System registers a persistent Delivery principal for each thread and records
short-lived Zitadel tokens against the current binding and generation. The host
owner obtains those tokens, polls the guest's loopback relay through an
OpenShell service forward, and attaches the matching token before forwarding an
allowlisted callback to System. The guest never receives host service credentials
or the ability to choose a System origin.

Callbacks carry `x-system-minion-binding`. System checks the agent principal,
issued token, live generation, conversation, actor, grant and capability. A newer
generation or acknowledged suspension revokes the previous execution authority.
The existing generation-specific session assertions remain in this candidate;
they do not replace the principal and generation checks. Minion-placed
conversations never fall back to the host runtime.

Lifecycle: `requested → starting → active → suspend_requested → quiesced →
suspending → suspended`, then a delivery records one wake request. The minion
checkpoints and calls `team.suspend`; System observes the finished turn from Adam
history (no inference); the owner acknowledges, stops exactly that sandbox and
records `stopped`. Each wake activates the next System generation; System refuses
stale or concurrent activations, and the owner holds an exclusive lock on its
runtime so a second owner cannot start.

## Run it

`cargo dev` (see `apps/cli/README.md`) builds the images and runs the whole stack,
including the owner and sandbox loopback relay. To run the owner by hand against another stack:

```sh
SYSTEM_SERVICE_IDENTITY_FILE=<private owner identity JSON> \
XDG_CONFIG_HOME=… XDG_STATE_HOME=… OPENSHELL_LOCAL_TLS_DIR=… \
system-agent minion-owner --runtime <private dir> \
  --openshell-cli <openshell> --gateway <name> --image sha256:<minion image ID> \
  --policy <thread-minion policy> --workspace-image sha256:<workspace image ID> \
  --workspace-policy <team-workspace policy> --system-url http://127.0.0.1:<studio>
```

The runtime directory holds `execution.json`, the owner's records
(`owner-state.json`), its credential-free journal (`owner-journal.jsonl`) and
members' Codex sign-ins under `credentials/<member>/`. Use immutable image IDs,
never tags. Images contain `/usr/local/share/system-minion/{source,binary}.sha256`.

The authored agent uses Vertex through the gateway's configured `vertex-local`
provider; the workload never receives the provider credential. `policy.yaml` permits the configured model route and denies direct System
egress. The guest uses its loopback callback relay. Confirm with `openshell policy get NAME --full -o json`.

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

## Coding subscriptions and the team workspace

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

The owner drives OpenShell through its CLI against one local gateway. This example does not qualify hosted
placement through the tenant `sandbox-access` service or its immutable guest
image. Those belong to the separate production-backend qualification. Recipient inbox acknowledgement
and crash-after-send recovery, external channels and Studio acceptance are unrun.
Committed-runtime observations from minions stay in the sandbox spool because
minions have no broker authority.

The Discovery workspace and delivery thread images use the same `system-agent`
executable. Its prepared binding selects the corresponding isolated authored
role: `workspace` uses Discovery and `thread` uses Delivery. For offline
compilation or inspection, set `SYSTEM_AGENT_ROLE=delivery`; runtime selection
rejects a role that conflicts with the prepared binding.
