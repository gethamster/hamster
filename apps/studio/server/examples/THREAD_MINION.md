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
| Lifecycle owner (`run_thread_minion_owner.py`) | host | lifecycle bearer, OpenShell gateway CLI state |
| Minion ingress (`thread_minion_ingress.py`) | host | TLS key only; forwards one callback path |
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
history (no inference); the owner acknowledges, stops exactly that generation
with Adam's `adam-openshell-thread`, and records `stopped`. Each wake advances
the Adam ownership generation; a concurrent owner is refused by its lease.

## Build

Run from `/Users/maxtuzz/dev/supabuild/runs/local-foundation`.

```sh
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk
cargo build --config "$PWD/local-cargo.toml" --manifest-path repos/system/apps/agent/Cargo.toml --locked --offline --bin system-agent
cargo build --manifest-path repos/system/apps/studio/server/Cargo.toml --locked --offline --example local_team
cargo build --manifest-path repos/adam/Cargo.toml --locked --offline -p adam-sandbox-openshell --bin adam-openshell-thread
# Images build from the folder holding system/ and adam/; the `override`
# context holds adam-override.toml patching Adam to /src/adam (`cargo dev`
# writes one to ~/.local/share/supabuild/dev/build/image).
DOCKER_BUILDKIT=1 docker build -f repos/system/apps/studio/server/examples/thread-minion/Dockerfile \
  --build-context override=<dir with adam-override.toml> -t supabuild/thread-minion:candidate repos
docker image inspect supabuild/thread-minion:candidate --format '{{.Id}}'
```

For everyday development, `cargo dev` (see `apps/cli/README.md`) builds and runs
this whole stack, including the team workspace, from one command.

Use the printed immutable image ID below, never the tag. The image contains
`/usr/local/share/system-minion/{source,binary}.sha256`. Copy host binaries into
the private runtime and record their hashes before running them.

## Start (each in its own terminal; check ports first)

Use a new private runtime per candidate (here `/tmp/supabuild-thread-minion-01`)
and ports that do not collide with the retained demo (18790/18791).

```sh
R=/tmp/supabuild-thread-minion-01 F=/tmp/supabuild-local-foundation-runtime
E=repos/system/apps/studio/server/examples
python3 $E/run_local_team.py --runtime $R --foundation-runtime $F --binary $R/bin-final/local_team \
  --web-dir repos/system/apps/studio/web/dist --port 18800 --agent-port 18801 \
  --revision thread-minion-candidate --minion-provider openshell
python3 $E/run_team_chief.py compile --runtime $R --foundation-runtime $F --binary $R/bin-final/system-agent \
  --source repos/system/apps/agent --openshell-cli /tmp/supabuild-local-foundation-upstream/bin/openshell \
  --workspace-image sha256:dd70dbe6de24fcb7427bf1cdf2e9d3d37c25eea90fc74bf57cccb2073c509d95 \
  --port 18801 --system-port 18800 --revision thread-minion-candidate \
  --transport-token /tmp/supabuild-team-alignment-trial2/transport-token
python3 $E/run_team_chief.py serve ...same arguments...
python3 $E/thread_minion_ingress.py --certificate $F/mcp-tls/server.pem --key $F/mcp-tls/server.key \
  --port 18793 --system-port 18800
python3 $E/run_thread_minion_owner.py --runtime $R --foundation-runtime $F \
  --openshell-cli /tmp/supabuild-local-foundation-upstream/bin/openshell \
  --thread-cli $R/bin-final/adam-openshell-thread --image sha256:<minion image ID> \
  --policy $E/thread-minion/policy.yaml --system-port 18800
```

The top-level Chief uses the existing local Anthropic relay only if it reasons;
in this slice it served the MCP bridge and recorded no runs. Minions use the
gateway's `anthropic` provider; the workload never receives the provider key.
`policy.yaml` allows only `/usr/local/bin/system-agent` to reach the ingress and
`api.anthropic.com`. Confirm with `openshell policy get NAME --full -o json`.

## Connect actual clients

`run_team_client.py` reads the candidate's fresh grants privately and never
overwrites a transcript. Claude Code is member A (Local founder), Codex member B
(Demo teammate). Use fresh log names.

```sh
python3 $E/run_team_client.py claude --runtime $R --mcp-url http://127.0.0.1:18801/eve/v1/mcp \
  --log-name founder-1.jsonl --prompt 'threads.create ..., threads.command add_participant ..., team.start ...'
python3 $E/run_team_client.py codex --runtime $R --mcp-url http://127.0.0.1:18801/eve/v1/mcp \
  --log-name teammate-1.jsonl --prompt 'Read only. team.get for threadId ...'
```

Founder demo: create and share a thread, `team.start` with instructions to read,
draft privately, ask the teammate one shared question and suspend. Watch the owner
journal create/ready/stopped the thread sandbox. Both clients read `team.get`
while the sandbox is `Stopped` (no wake, no model call). The teammate answers with
`team.answer`; the owner wakes the next generation and the same Adam session
continues from its preserved draft, then suspends again.

Inspect without waking: `team.get`; `openshell sandbox get tm-…`; the owner's
`owner-journal.jsonl`; and read-only SQL on `team_minion_environments`,
`team_minion_bindings` and `team_minion_suspensions` in the candidate schema.
Private Adam history lives in the sleeping sandbox; a transcript read returns
unavailable rather than waking it.

## Contract probe

```sh
python3 $E/run_team_delivery_check.py --foundation-runtime $F --log /tmp/<fresh>.log \
  --contract generation_bindings_suspension_and_wake
```

It runs all migrations in a new schema, checks placement, starting/ready gating,
activation replay and conflicts, derived-key callback verification, suspension
receipts, quiescence/acknowledge/stop ordering, revocation, deduplicated wake and
racing owners, then drops the schema.

## Coding subscriptions and the team workspace (ADR 0006)

Store a member's subscriptions once (hidden input; nothing on argv or disk for
Claude): `python3 $E/store_member_credentials.py --runtime $R --foundation-runtime $F
--openshell-cli … --member founder --claude [--codex-auth $CODEX_HOME/auth.json]`.
Threads started by that member get a `claude-sub-…` provider; Codex needs a
throwaway `CODEX_HOME=$(mktemp -d) codex login`. Under `cargo dev`, members
connect these themselves in Studio (Settings, Coding subscriptions), which
writes the same provider and file.

Pass `--workspace-image` (built from `team-workspace/Dockerfile`) and
`--workspace-policy $E/team-workspace/policy.yaml` to the owner, then place the
project's Chief workspace with the lifecycle action `workspace_ensure
{projectId}`. Members talk to Chief with `conversations.create` and
`conversations.message`; Chief delegates delivery with `system_team_delegate`.
Record `workspace_lost` to replace a workspace; drafts restore from checkpoints.

## Not covered here

Coding sessions (start/steer/inspect/cancel/resume) inside the thread sandbox,
recipient inbox acknowledgement and crash-after-send recovery, external channels,
replacement-sandbox recovery and Studio acceptance in this candidate are unrun.
The first delivery to a newly booted minion currently needs one 30-second retry
("session is starting"). Committed-runtime observations from minions stay in the
sandbox spool because minions have no broker authority.
