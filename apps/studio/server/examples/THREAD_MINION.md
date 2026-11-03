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
| Lifecycle owner (`system-agent minion-owner`) | host | Renewable sandbox-owner identity; no gateway credential |
| Callback relay (`system-agent system-relay`) | sandbox loopback | Bounded callback queue; no host credential |
| Delivery role (`system-agent` through the `system-minion-entry` shell launcher) | thread sandbox | One generation's session context |

System registers a persistent Delivery principal for each thread and records
short-lived Zitadel tokens against the current binding and generation. The host
owner obtains those tokens, polls the guest's loopback relay through an
authorized ForwardTcp tunnel, and attaches the matching token before forwarding an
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
including sandbox access, the owner and the sandbox loopback relay. To run the
owner by hand against another stack:

```sh
SYSTEM_SERVICE_IDENTITY_FILE=<private sandbox-owner identity JSON> \
system-agent minion-owner --runtime <private dir> \
  --sandbox-access <access origin> --workspace <tenant> [--sandbox-access-ca <CA PEM, required for https>] \
  --policy <thread-minion.yaml> --workspace-policy <team-workspace.yaml> \
  [--model-provider vertex-local] --system-url <studio origin> \
  --ingress-listen <addr:port> --ingress-url <owner ingress origin>
```

The owner is the only component that places sandboxes. Its placement trait
(`minion_owner/placement.rs`) has one implementation, OpenShell through sandbox
access. Each call carries the owner's token and the Studio context of the thread
(its conversation and starter) or team workspace (the project and System's placement
actor); access admits only the operator-pinned image and policy pairs and asks
Studio to authorize the exact `tm-`/`tw-` name. Images and resources come from the
`thread-minion` and `team-workspace` templates access enrolled; both images are built
by `sandboxes/environments/Dockerfile`. Studio reaches each environment at
`<ingress>/sandboxes/<name>/`; the ingress forwards only requests carrying a Studio
assertion valid for the current generation. The owner deletes replaced workspace
environments and retires finished threads.

The runtime directory holds `execution.json`, the owner's records
(`owner-state.json`), its credential-free journal (`owner-journal.jsonl`) and
members' Codex sign-ins collected from System under `credentials/<member>/`. Images contain `/usr/local/share/system-minion/{source,binary}.sha256`.

The authored agent uses Vertex through the gateway's configured `vertex-local`
provider; the workload never receives the provider credential. `policy.yaml` permits the configured model route and denies direct System
egress. The guest uses its loopback callback relay.

## Organization model connections

On native installations, Settings → Models offers separate OpenRouter and Tuara
connections. Saving an API key creates an OpenShell provider named
`openrouter-<connection UUID>` or `tuara-<connection UUID>`. Studio stores only
that name and the connection state. Revoking a connection deletes its provider;
the key is never written to Studio's database or a sandbox environment.

The operator imports `openrouter.profile.yaml` and `tuara.profile.yaml` into the
tenant workspace (`cargo dev` imports them automatically). Both profiles restrict
bearer injection to their own HTTPS endpoint and `/usr/local/bin/system-agent`.
Sandbox access validates the profile, credential name and provider namespace;
Studio rechecks organization administrator authority before every credential write.

Choosing **Use connection** selects that provider's credential. The owner attaches
selected organization providers when creating a thread or team workspace, after
Studio authorizes the exact names. Existing sandboxes retain their creation-time
attachments. The frozen native package still determines the runtime provider and
model; selecting a credential does not rebuild a package or change an existing
conversation's model. Packages support `openrouter` and `tuara` as distinct native
providers. The default local development package remains Vertex. Hosted model
federation and broker-only installations retain their separate enrollment path.

Claude Code subscriptions also use OpenShell providers (`claude-sub-<member>`).
Codex sign-in remains different: Codex reads and rotates its own `auth.json`, so
the lifecycle owner delivers that file privately to the member's thread sandbox.
Moving Codex credentials into OpenShell would also require gateway-owned token
refresh; the current implementation does not claim that custody boundary.

## Exercise it

Connect a client to Chief's MCP endpoint with a fixture grant, then: create and
share a thread, `team.start` with instructions, and watch the owner journal record
created/ready/stopped. Both members read `team.get` while the sandbox is `Stopped`
(no wake, no model call). Answer a recorded question with `team.answer`; the owner
wakes the next generation and the same Adam session continues, then suspends.

Inspect without waking: `team.get`; `openshell sandbox get tm-…`; the owner's
`owner-journal.jsonl`; and read-only SQL on `team_delivery_environments`,
`team_delivery_bindings` and `team_delivery_suspensions` in the candidate schema.
Private Adam history lives in the sleeping sandbox; a transcript read returns
unavailable rather than waking it. The lifecycle contract itself is covered by
`team_work::minion_tests` (run with `TEST_DATABASE_URL`).

## Code checkpoints

A thread's code survives the loss of its sandbox. After every
`system_coding_session` call (at most once a minute while a session is still
writing, always once it settles) and before suspension, the minion captures
`/sandbox/repos/*` and `/sandbox/app`: per repository, a git bundle of every
local branch plus a snapshot commit of the working tree (tracked and untracked
files, honouring `.gitignore`), excluding what `origin/HEAD` already has. It
uploads the archive to System as `team.code_checkpoint` parts of at most 1 MiB
(16 MiB in all) and commits it; System verifies the digest, keeps the latest
three per thread (migration 0074) and stores the bytes in knowledge object
storage. Unchanged work is not uploaded again.

When a generation activates in a sandbox other than the one the latest
checkpoint came from, `activate` returns `codeCheckpoint`. The owner fetches each
part (`thread_code_checkpoint`), checks it, and uploads it to `boot/code/` before
`ready`. The entry runs `system-agent code-restore` after cloning: it applies the
checkpoint only to a pristine clone or an absent `/sandbox/app`, so a restarted
sandbox, a repeated boot or work done since restore is never overwritten. Commits
pushed after the checkpoint win over it; the superseded working tree stays in
`refs/system/checkpoint`. The outcome is in `/sandbox/.coding/restore.json`, and
the replacement continuation tells the agent to read it. Uncommitted work done
after the last checkpoint, in-progress merges and the staged/unstaged split are
not recovered; nested repositories (submodules) are recorded only as their
commit. The eval is `apps/agent/evals/thread_code_recovery.rs`.

## Coding subscriptions and the team workspace

Members connect their own Claude Code or Codex sign-in in Studio (Settings,
Coding subscriptions). Studio writes the Claude token as the member's
`claude-sub-…` provider through sandbox access; threads a member starts attach it,
and the guest sees only a placeholder. Codex refreshes its own tokens, so it remains
the in-sandbox exception: Studio holds a saved sign-in only until the owner collects
it at the member's next thread activation, and the owner uploads it once per sandbox.

Studio requests one Chief workspace for every project (at startup and every ten
seconds for projects created since), and the owner places it. The privileged
lifecycle action `workspace_ensure {projectId}` requests one immediately. Members talk to Chief with `conversations.create`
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
