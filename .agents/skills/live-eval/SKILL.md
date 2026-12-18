---
name: live-eval
description: >-
  Validate the affected real user journey on the requested running target.
  For tenant iteration, smoke-test the deployed revision through normal
  authentication while watching correlated traces. Use cargo dev for a
  requested local-stack target.
metadata:
  audience: "contributors"
---

# Live eval

Validate the requested target through its real user-facing interface and normal
authentication. For tenant iteration, use the deployed tenant on the intended
revision. Exercise the affected journey and watch its correlated traces and
errors while the smoke runs. Use the existing System MCP at `<origin>/mcp` when
the change affects that interface, including real agents and models when the
journey requires them.

## Deployed tenant smoke

Confirm the tenant's installed revision and runtime selection. Reuse its normal
authenticated session and existing smoke or eval tools. Record the start time,
operation or trace IDs, result, and completion time. Use `read signals` to select
the project's telemetry scope, then inspect `signals/traces` and `signals/errors`
for the smoke window. Read `signals/traces/<traceId>` for a correlated trace.
Report a missing trace source explicitly and repair failures in the affected
operation before rerunning its smoke.

Complete tenant iteration when the intended revision serves the tenant and the
affected journey passes with its trace evidence. Report commit creation,
acceptance on `main`, build, deployment readiness, and smoke completion times.
The local-stack commands below apply when a local stack is the requested target.

Scenarios are throwaway by default: write them in the session scratchpad, run them, and
report what was observed. Committed tests stay the repository's choice
([verified-delivery](../verified-delivery/SKILL.md)); this skill exists so checking a
change does not require writing one.

## 1. Get a local stack on the intended revision

`cargo dev` runs the whole stack; see `apps/cli/README.md`. Slots let stacks run side by
side (`SUPABUILD_DEV_SLOT=N`, ports shifted by `N×1000`, web on `28765 + N×1000`).

- Reuse the slot you own if it is up: `python3 -I .agents/skills/live-eval/scripts/live_eval.py status`.
- Otherwise pick a free one (`docker ps | grep supabuild-dev` shows slots in use) and
  start it in the background from the checkout under test:
  `SUPABUILD_DEV_SLOT=4 cargo dev up --no-open`. The first start builds everything and
  takes a while; it needs a `.env` (copy `.env.example`) and about 20 GiB of free disk.
  With `AWS_PROFILE` set (and signed in) Chief runs on Bedrock; without it, connect a
  provider in Studio's first-run setup before asking Chief anything.
- For Studio or MCP-only checks (OAuth, setup, source, GitHub connect) that start no
  Discovery or Delivery work, `SUPABUILD_DEV_SLOT=4 cargo dev up --no-open --no-sandboxes`
  skips the sandbox images, OpenShell gateway and sandbox placement, so it starts much
  faster. Anything that needs a sandbox fails there; restart without the option.
- A stack serves the revision it was started from. After changing or merging code,
  stop it (Ctrl-C or stop the background task) and start it again before testing.
- Never stop, reset or reuse another person's slot. `cargo dev reset` only on your own,
  and only when a fresh install is what you are testing.

Run every command below with the same `SUPABUILD_DEV_SLOT`.

## 2. Connect

```sh
python3 -I .agents/skills/live-eval/scripts/live_eval.py connect           # the seeded founder
python3 -I .agents/skills/live-eval/scripts/live_eval.py connect --teammate
```

It signs in with the slot's seeded account (`fixture/logins.json`), registers an OAuth
client, consents for the account's first project (`--project <id>` for another) and
exchanges the code, exactly as Grok or ChatGPT would. The token is cached under the
slot's state directory with private permissions; `--fresh` replaces it. A new account
with no project needs one created in Studio first.

## 3. Call and run

One call, printing the tool's structured result:

```sh
python3 -I .agents/skills/live-eval/scripts/live_eval.py call read '{"path":"/"}'
python3 -I .agents/skills/live-eval/scripts/live_eval.py call create '{"path":"knowledge/scope/x.md?key=k1","body":"---\ntype: scope\n---\n# X\n"}'
```

A scenario is a Python file run with a ready `ev`:

```python
saved = ev.call("create", path=f"knowledge/scope/x.md?key={ev.key('save')}", body=CONTENT)
ev.expect(not saved["isError"], "saved", saved)
ask = ev.call("create", path=f"discovery?key={ev.key('ask')}", body="Propose a scope for …")
settled = ev.wait_discovery(ask["invocationId"])          # follows the real Chief
ev.expect(settled["status"] == "completed", "discovery finished", settled)
```

- `ev.call(tool, **arguments)`: one `tools/call`; the structured result plus `isError`.
- `ev.key(name)`: a fresh idempotency key per run, so reruns don't replay.
- `ev.wait(path, done, timeout)`, `ev.wait_discovery(id)`, `ev.wait_thread(id)`: re-read
  until settled.
- `ev.expect(condition, label, detail)`: prints PASS or FAIL; the run exits non-zero
  on any failure.
- `ev.share(file, caption, target, side=None, pair=None)`: puts a capture on a stack
  target (`thread:<id>`, `change:<id>`) as media and returns the item with its `link`.
- `ev.mcp.tools()` lists what this host sees; `ev.mcp.project` is the granted project.

Run it with `python3 -I .agents/skills/live-eval/scripts/live_eval.py run <scratchpad>/scenario.py`. `--teammate` runs it as the
second member, for permission and multi-person journeys. Examples worth reusing live in
`scenarios/`; copy one to the scratchpad and adapt it.

Discovery asks and delivery threads call real models and can take minutes. Say before
running a scenario that starts agent work, keep it to the asks the change needs, and let
it finish rather than replaying it.

## Onboarding, end to end

`onboarding/onboarding_eval.py` runs the public prompt ("Set up Hamster OSS for me: connect
<account MCP URL> and start onboarding.") with Claude Code as the agent, and grades the chat.
The account server is `dashboard-dev`; its tenant manager reports the instance ready at this slot.
`onboarding/mcp_shim.py` plays the client's connector UI: sign-in approval, and adding the
instance server followed by a restart. A script plays the person. It approves sign-ins and
the card page over HTTP. It asks you at the terminal only for the GitHub App install, GitHub
connect, and the coding sign-in (entering the code the agent shows, or pasting back a code
when the page gives one).

1. Start a fresh slot (nothing connected) with a GitHub App: `cargo dev github-app`, then
   `SUPABUILD_DEV_SLOT=N cargo dev up --no-open`.
   Put `STUDIO_PROVIDER_SIGNIN=hosted` in `.env` first, so the Claude sign-in is the one
   hosted members get (a code to paste back), not a loopback listener only a local
   browser can reach.
2. In oss-dashboard (private), build `cargo build -p dashboard-dev` and start
   `dashboard-dev up --state-dir <dir> --tenant-origin http://localhost:<slot web port>`.
   Wait for `Ready: http://localhost:<port>`; that Vite origin also serves `/mcp` and OAuth.
   Without Stripe keys, funding uses an invitation code. Each run mints one with a new person,
   and the person's first message includes it.
3. Run, with the same slot:
   ```sh
   SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/live-eval/onboarding/onboarding_eval.py \
     --account-origin http://localhost:<dashboard port> \
     --dashboard-dev <oss-dashboard target>/debug/dashboard-dev --dashboard-state <dir> \
     --repo <owner/throwaway-repo> [--judge]
   ```

Graders check the tool trace and an independent `read source`. They cover these rules:
- the agent reads state first;
- it creates at most one instance;
- it starts GitHub connect, the coding sign-in and the repository choice in chat;
- it sends no Settings link while `source` is listed;
- it sends one step per message;
- it does not claim progress without reading state again;
- the run ends with `ready: true`.

`--judge` adds an LLM grade of the messages. The run directory under the slot's state
directory keeps `transcript.jsonl` and `report.json`. Run it after changing the account MCP or
the instance setup paths.

This eval does not cover real tenant provisioning, DNS and TLS, Stripe's hosted page, or a
hosted client's own UI. The release canary covers those.

## 4. Decide and report

Pass only on what the stack returned: the results, the operation and document IDs, and
the revision the slot serves. A failure is a finding to fix forward, not a reason to
change the scenario until it passes. Report which layers ran (OAuth, MCP transport,
Studio, Discovery, Delivery, models) and what was not exercised, such as a hosted
client's own UI.

**Captures go on the eval's thread as media.** A screenshot or short recording cited
in a report or a journey's `observed` note goes on the thread of the work under test (the
hamster-oss work file's `thread:`) on the team's instance, through your own
connection to it, as that skill's [media steps](../../../apps/studio/agent-kit/skills/hamster-oss/references/media.md#as-you-go)
say: `create media?key=<key>&type=…&size=…&sha256=…&target=thread:<threadId>` with a
caption, then `curl --fail --upload-file`. Cite it by its media link,
`<instance origin>/api/v1/media/<mediaId>`, which opens for anyone signed in who can read
the thread, never by a file name that exists only on this machine
(`r4-e2e3-….png`). When the scenario itself exercises media on the stack,
`ev.share(file, caption, target="thread:<id>")` or
`live_eval.py media <file> --target thread:<id> --caption '<one line>'` creates and uploads
the item there and prints its stack link.

Clean up what the eval created when cleanup is part of the change; leave the slot
running if you will test again, and stop it when done
([workspace-cleanup](../workspace-cleanup/SKILL.md)).
