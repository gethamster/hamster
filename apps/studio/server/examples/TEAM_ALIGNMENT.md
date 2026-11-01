# Retained local team demo — Slice 2

The retained team journey uses Claude Code as Local founder and Codex CLI as Demo
teammate. See the umbrella `docs/team-alignment-handoff.md` for exact results and
limits. Historical failed trials are preserved. This is a local development
candidate, not PR/release or hosted qualification.

Run from `/Users/maxtuzz/dev/supabuild/runs/local-foundation`. Retain private state
outside Git and use the explicit local Adam override. Do not recreate existing
worktrees, schemas, credentials, runtime databases or sandbox identities.

## Build and start

```sh
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk
cargo build --config "$PWD/local-cargo.toml" --manifest-path repos/system/apps/agent/Cargo.toml --locked --offline --bin system-agent
cargo build --manifest-path repos/system/apps/studio/server/Cargo.toml --locked --offline --example local_team
pnpm --dir repos/system/apps/studio/web --config.verify-deps-before-run=false run build
```

Existing fixture state is `/tmp/supabuild-team-alignment-trial2`; existing provider
configuration is `/tmp/supabuild-local-foundation-runtime`. Launch each service in
its own terminal, only after checking that its port is free or stopping the exact
previous task-owned process. Never start a second writer on the same runtime DB.

```sh
python3 repos/system/apps/studio/server/examples/run_local_team.py \
  --runtime /tmp/supabuild-team-alignment-trial2 \
  --foundation-runtime /tmp/supabuild-local-foundation-runtime \
  --binary repos/system/apps/studio/server/target/debug/examples/local_team \
  --web-dir repos/system/apps/studio/web/dist
```

For Chief, run this with `compile` after a source change, then with `serve` in a
separate terminal. Compilation copies artifacts while preserving the runtime DB.

```sh
python3 repos/system/apps/studio/server/examples/run_team_chief.py serve \
  --runtime /tmp/supabuild-team-alignment-trial2 \
  --foundation-runtime /tmp/supabuild-local-foundation-runtime \
  --binary repos/system/apps/agent/target/debug/system-agent \
  --source repos/system/apps/agent \
  --openshell-cli /tmp/supabuild-local-foundation-upstream/bin/openshell \
  --workspace-image sha256:dd70dbe6de24fcb7427bf1cdf2e9d3d37c25eea90fc74bf57cccb2073c509d95 \
  --compatible-deployment build:e90eab83aa53dd2a289b34b738f3ba4b \
  --compatible-deployment build:fc5b411512c120651f51d130343510fa \
  --compatible-deployment build:06dab934476241265b6c394aa7420974
```

Chief uses loopback18792 for Anthropic. The retained transport sandbox is
`sb-team-model`; it holds the existing managed provider, not an exported key.
`run_team_transport.py relay` and `run_team_transport.py forward` reconnect the
two long-running transport processes with `--runtime`, `--foundation-runtime`
and `--openshell-cli` as above. Check port18792 first; do not duplicate them.

For a fresh transport only, build `team-model-transport/Dockerfile`, inspect its
immutable digest, then use `run_team_transport.py create --image sha256:...`.
Creation refuses an existing name. Verify the effective Anthropic policy before
sending model requests. This recipe is local-only, not a tunnel for Grok Bot.

## Inspect without invoking Chief

The private Claude Code MCP configuration is
`/tmp/supabuild-team-alignment-trial2/claude-client/mcp.json`. It binds only the
Local founder grant. Never paste that token into prompts or tracked files.

```sh
claude --setting-sources '' --tools '' --strict-mcp-config \
  --mcp-config /tmp/supabuild-team-alignment-trial2/claude-client/mcp.json \
  --allowedTools mcp__supabuild__system_workflow --permission-mode dontAsk \
  --no-session-persistence \
  -p 'Use system_workflow team.get for threadId 30d541ec-c800-4e98-aac1-08478bfd1c86, then knowledge.accepted with applicability reviewer-settings. Summarize the shared state. Do not send a follow-up or start work.'
```

Claude Code may reason to formulate its tool call. The System `team.get` operation
itself does not start Chief inference. The read-only contract probe verifies both
member grants, private transcript denial and exact accepted source bytes:

```sh
python3 repos/system/apps/studio/server/examples/check_team_trial.py \
  --runtime /tmp/supabuild-team-alignment-trial2 \
  --foundation-runtime /tmp/supabuild-local-foundation-runtime \
  --thread 30d541ec-c800-4e98-aac1-08478bfd1c86 \
  --conversation b5ef2a98-8fb8-4e21-87d8-eb9f7bd7ea04 \
  --output /tmp/supabuild-team-alignment-trial2/read-check.json
```

`probe_team_busy.py` takes those same arguments plus a **fresh** `--operation`
value. It submits two identical follow-ups and measures direct MCP reads during
actual model inference. It preserves files and emits only redacted observations.
Inspect final turn/delivery counts too; its immediate timing sample alone does
not establish full lifecycle or two-actual-client acceptance.

## Repeat the two-client walkthrough

The client launcher reads the existing scoped grants privately and refuses to
overwrite a transcript. Claude uses member A; Codex uses member B. It does not
change either client's normal configuration or ask for another provider key.
Client logs remain outside Git. Use a fresh log filename for each run.

```sh
python3 repos/system/apps/studio/server/examples/run_team_client.py claude \
  --runtime /tmp/supabuild-team-alignment-trial2 --log-name founder-demo-1.jsonl \
  --prompt 'Read team.get for threadId 30d541ec-c800-4e98-aac1-08478bfd1c86, then knowledge.accepted applicability reviewer-settings-scope. Explain the conflict, founder answer and accepted revision. Read only; do not wake Chief.'
python3 repos/system/apps/studio/server/examples/run_team_client.py codex \
  --runtime /tmp/supabuild-team-alignment-trial2 --log-name teammate-demo-1.jsonl \
  --prompt 'Read team.get for threadId 30d541ec-c800-4e98-aac1-08478bfd1c86, then knowledge.read revision 662b737d-d927-4967-a48b-e84b80ecaa58. Confirm the scope preserves mandatory checks and all three published files are present. Read only; do not wake Chief.'
```

Open the retained authenticated Studio tab at
`http://localhost:18790/#thread=30d541ec-c800-4e98-aac1-08478bfd1c86`.
Expand Accepted decisions: the review policy remains at `dc250412-...`, billing
at `bebbc1be-...`, and the adopted scope is `662b737d-...`. Read the two attributed
founder answers and the workspace-paused status. This UI flow was exercised.
If the local browser session expires, use the fixture's supported smoke-login
API and its private service configuration; never manufacture browser cookies.

To demonstrate another actual resume, use Codex `team.message` with a **fresh**
operation ID and ask Chief to read unchanged files, record progress and suspend.
Repeat the identical message/operation ID; it must queue only one delivery. Watch
`team.get` without sending further messages. Do not use `team.start` to simulate
resumption. Publication and acceptance are separate actions; the agent cannot
invoke human acceptance through its external grant.

The separate control connection `bd1970b8-...` is intentionally revoked. Do not
restore it or use it for a new demo. The founder and teammate connections remain
usable. Preserve the old failed control, its terminal session and private files.

The launcher defaults to no compatible prior deployments. The allowlist above
is specific to this reviewed retained-state upgrade; do not wildcard it. After
another code change, qualify compatibility before adding an exact deployment ID.

Delivery execution, hosted GCS, replacement-sandbox recovery and release gates are
unrun here. Grok Bot/ax-bridge remains a future integration reference; this demo
uses Claude Code and Codex at the user's direction.
