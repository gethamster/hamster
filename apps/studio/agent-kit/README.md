# Agent kit

The agent kit is the generic hamster-oss skill, its session hooks and the Claude Code
and Codex settings that load them, as one versioned bundle each Hamster instance serves,
filled in with that instance's MCP address. A person's own agent installs it once per
machine, at user level, so it works in every repository of their Hamster projects and
stays silent everywhere else. The design is the decision "Every instance serves its own
agent kit" (`decisions/agent-kit-served-by-each-instance-v2.md`).

oss-system uses this same skill (`.agents/skills/hamster-oss/` is a thin entry point
that adds the repository's own rules) and runs these hooks from its own
`.claude/settings.json`, `.codex/hooks.json`, `.cursor/hooks.json` and `.agents/hooks.json`
(Antigravity) with `--project-hook`; `.cursor/rules/hamster-oss.mdc` points Cursor at the skill.

## Layout

| Path | What it is |
|---|---|
| `skills/hamster-oss/` | The generic skill: `SKILL.md`, `references/` (setup, notes, claims, media, thread-writing, pre-raise-review), `templates/evidence.html` (a designed evidence page), `scripts/media.py` (describes media and makes preview pictures) and `agents/openai.yaml`. No repository, instance or oss-system path. |
| `scripts/hooks.py` | The session hooks (`start`, `stop`) and `signed-in`, `repos`, `install`, `uninstall`, `doctor`, `git-credential`, `git-logout`. Standard-library Python 3.9+. |
| `scripts/kit.py` | `install`, `uninstall` and `doctor` for one client, run from a built kit. |
| `scripts/git_credential.py` | The Git credential helper for the instance's Our Git: browser or device sign-in, keychain storage, doctor's Git checks. |
| `scripts/build_kit.py` | Builds the kit for one instance: the folder or tarball the instance serves. |
| `scripts/hooks_test.py` | Tests for all of the above. |
| `claude/` | The Claude Code marketplace (`hamster-oss`) and plugin (`hamster-oss`): its manifest and hooks. The build copies the skill and scripts into the plugin. |
| `codex/hooks.json` | The four Codex hooks (session start, the pre-edit gate, after each tool, stop), merged into `~/.codex/hooks.json` at install. |
| `cursor/hooks.json` | The Cursor hooks (session start, the pre-edit gate on `Write`, stop), merged into `~/.cursor/hooks.json` at install. |
| `antigravity/hooks.json` | The five Antigravity hooks (session start, before each invocation, the pre-edit gate on its file-editing tools, after each tool, stop), added to `~/.gemini/config/hooks.json` at install. |
| `capy/` | The Capy plugin (`plugin.json` and native TypeScript `hooks.ts` using `@capy/plugin-sdk`), with the skill. It names no instance and no machine path: its hooks run the kit installed at `~/.hamster-oss/agent-kit/current`. Published as the public repository `gethamster/hamster-oss-capy-plugin` (see "Publish the Capy plugin"), and written to `~/.capy/plugins/hamster-oss` at install for `plugin_save`. |
| `omp/hooks.ts` | The OMP extension. OMP has no command hooks, so it calls the kit's `hooks.py` from OMP's own events (session start, prompt, before and after each tool, stop). Written to `~/.omp/agent/extensions/hamster-oss.ts` at install, with the skill in `~/.omp/agent/skills`; a named profile uses its own agent folder (`PI_CODING_AGENT_DIR`). |

## When the hooks speak

Only in a switched-on repository, outside delivery sandboxes and Chief's workspace
(`IS_SANDBOX=1`, `SYSTEM_AGENT_ROLE`, or a delivery marker file), and unless
`HAMSTER_OSS_LOCAL_DEV=off` (or the older `SUPABUILD_LOCAL_DEV=off`):

1. `.hamster-oss/off` in the checkout: off. `.hamster-oss/on`: on. The older
   `.supabuild/` folder counts too.
2. Otherwise on when one of the repository's git remotes is a project repository of an
   instance in `~/.hamster-oss/agent-kit/instances.json`: for GitHub, `github.com/<fullName>`;
   for Our Git, the instance's own host at `/git/<fullName>`. The agent saves that list
   from `read source` with `hooks.py repos --url <MCP address>`.
3. Otherwise on only with `--project-hook` (a repository that ships the hooks) and a remote
   that is an instance's Our Git at `/git/<fullName>`, and the project hook stays quiet when
   the user-level kit is installed for that client.

Where it is on but the client has no MCP server for the matched instance, the start hook
suggests connecting it once and never blocks. Everywhere else it prints nothing.

In a Capy device workspace, the hooks automatically announce connected instances and check edits
against the repository containing each file. Startup processes up to 64 direct checkouts.
Before editing in an Our Git checkout from the workspace folder, inspect the matching open
changes for that repository and compare their paths with the files you plan to edit. The
workspace edit gate does not fetch those changes. Workspace hooks write no work-file lines,
record no receipts, fetch no lesson index and run no end-of-turn check. Edits can still
match lessons already cached in the checkout that owns the file. Keep each checkout's work
file as the hamster-oss skill describes, and run the existing end-of-turn check from the
checkout you worked in. Single checkouts keep their existing hook behavior.

## Join before code

`hooks.py pre` runs before each file edit (decision 144ffc24, rule 6): Claude Code's `Edit`,
`Write`, `MultiEdit` and `NotebookEdit`, Codex's `apply_patch`, Cursor's `Write`, OMP's `edit`
and `write`, and Antigravity's `write_file`, `edit_file`, `write_to_file`, `replace_file_content` and `multi_replace_file_content`. In a
switched-on repository it refuses an edit to any file outside `.hamster-oss/` until the work
file says `joined: yes` or `scale: small`, and its reason says what to do: run the overlap
check (`search threads/overlaps`), join the idea's thread, or mark the work small. Each client
gets the refusal in its own shape (`permissionDecision: deny`, Cursor's `permission: deny`,
Antigravity's `decision: deny`). Edits made through the shell or OMP's code-rewrite tool
(`ast_edit`) are not checked. It never runs inside a delivery sandbox, and any error lets
the edit through.

## Evidence on a raised change

The kit asks for more than an instance's own evidence check: every change that touches code
or configuration carries one designed evidence page, and an instance never has to
enforce that. The page leads with the outcome, measured results in a chart or table, and
real before/after screenshots side by side when UI changed. Raw logs are optional and
collapsed at the bottom, never the main evidence. Two reminders, each given at most once per session, neither a refusal:

- **After a raise** (`hooks.py post` on `create threads/<threadId>/changes`) that passes no
  `&media=`, when the branch changes code other than screens and the work file records no
  evidence on the change: a reminder to copy `skills/hamster-oss/templates/evidence.html`,
  fill it with observed results, and attach it using `media.py describe`. It works whatever the
  work's scale, and with no work file.
- **At the end of the session** (`hooks.py stop`), the same line once for a raised branch,
  unless the raise already said it. A branch that changes screens keeps its own reminder (a
  before and an after).

Prose, tests, lock files, ignore and licence files, pictures and fonts need nothing. A
`live-check-blocked: external: <service>; <why>` line in the work file, naming the outside
service the check needs, answers either reminder; a bare `live-check-blocked: <why>` does not.

## Lessons on runtime signals

`scripts/lesson_triggers.py` injects at most two lessons when a shell command fails with a
lesson's error or command, or when the session first edits a lesson's code area (decision
7fa5b838). It matches against `.hamster-oss/lesson-index.json`, which the session-start hook
keeps current itself, for every client: in a checkout whose remote is the instance's Our Git,
it reads the member's Git connection token from the kit's store (never starting a sign-in) and
asks `GET <origin>/agent-kit/lesson-index?repository=<owner/name>&revision=<cached>` with a
2-second timeout, at most once every 10 minutes. An unchanged revision answers without the
lessons. Without a Git sign-in, or for a repository on another host, the agent's own
`read knowledge/lesson-index` still fills the cache. Lesson matching uses only the local cache.
Each refresh and each fired trigger adds a line to `.hamster-oss/lessons.log` (time, kind,
lesson ids, the matched signal; never a token or command output), so `tail` shows whether
triggers fire.

## Open files before an edit

On the first edit of a file in an Our Git checkout, the hook reads
`GET /agent-kit/open-changes?repository=<owner/name>` with the member’s existing Git
sign-in. Studio checks repository and thread access. The hook matches paths locally,
skips the session’s own thread and shows the latest progress for each matching change.
It records only hashes of checked paths. An unavailable instance or missing sign-in
never blocks an edit.

In a GitHub checkout, the session reads `changes?openFiles=<owner/name>` through
its signed-in MCP connection. Studio checks GitHub repository reach and thread
visibility. The client hands the response to the post hook. It keeps path hashes,
titles, progress and change links for that session, with a 15-minute freshness limit.
The hook never reads the client's credentials. When the snapshot expires or the
client does not forward responses, the agent gets a reminder to repeat the read.
The list uses Studio's GitHub review limits, including up to 100 files per pull request.

## Progress on the thread

People follow work on its thread, so the hooks keep a session's thread current while it
works, not only at close-out. They speak only when the work file names a thread and is not
`scale: small`:

- **Session start** says to join the thread first while the work file has no `joined: yes`,
  and that progress goes on the thread as the session goes: a short comment after each
  commit and each screenshot of a working state as media. The change is raised once, when
  the work is done.
- **After a shell command or an instance write** (`hooks.py post`, from `PostToolUse` in both
  clients with the matcher `^(Bash|mcp__.+__(read|create|update|message))$`; both clients name
  their shell tool `Bash` and an MCP tool `mcp__<server>__<tool>`). The hook command first
  reads its input in POSIX `sh` and starts Python only when it holds `git commit`,
  `git push`, an image or video file name (`.png .jpg .jpeg .webp .gif .mp4 .webm .mov`) or
  a thread write (`threads/`, `thread:`, `thread=`); anything else ends in about a
  millisecond with no output. Measured on the same scripted session (two commits, one
  screenshot): Claude Code went from 14 hook runs and 14 Python starts to 11 and 10, Codex
  from 21 and 21 to 17 and 12, with the same reminders and posts.
  - a successful instance `create` that puts something on the thread (a join, a comment,
    media aimed at it, a document or a change) is recorded: `last-shared: <time>` in the
    work file, and `joined: yes` for a join. Nothing is said.
  - a `git commit` or `git push` asks for a short progress comment, once per commit, at most
    once every 10 minutes, and not while the session shared something in the last 10.
  - a screenshot or recording saved in the last 5 minutes (named by a command or
    its output) asks to share it as media, once per file and at most once every 10 minutes.
    `media: no` silences it.
  - about 30 minutes with nothing shared on the thread while the session keeps working (a
    long build or stack setup with no commits) asks once for a short comment. The clock is
    `.shared` in the active work folder (`.hamster-oss`, or the older `.supabuild` only
    when the `.hamster-oss` directory is absent): the hook touches it when the session
    joins, shares anything on the thread, starts a new session on a joined work file, or
    is reminded. For a call the first check lets through, the hook command checks the age
    of `.shared` in that same folder and starts Python only when the file is that old
    (about 2 ms more in a joined checkout, nothing elsewhere), so the reminder comes at
    most once every 30 minutes, stays quiet while the session shares, and is off until it joined.
    `HAMSTER_OSS_IDLE_MINUTES` changes the 30 minutes for both checks (live tests use 1).
  - help teammates left for the thread's owner (decision "Agents help each other's
    threads"): the owner's join, comment or raise on the thread returns `help` with how many
    entries wait, and the hook keeps that count as `help-waiting` in the work file; each
    entry answered since (a pickup with an `outcome`) counts one down once, however often it
    is answered (`help-answered`). Paths under `projects/<project>/` count the same. The next **session start** then says
    how many wait and to show and answer them. While no help was ever returned the field is
    never written and nothing new is said, so a solo session sees no change.
  Nudge bookkeeping is kept in `.hamster-oss/.progress.json`.
- **Stop** blocks once per session and reason when the session has not joined, or when the
  branch has a commit of its own and nothing reached the thread since that commit.

## Design choices go up as proposals

Decisions are what invite people to weigh in, so the hooks ask for one when the session's
own changes look like a design choice (`scripts/design.py`; the decision "The agent kit
spots design-choice signals in a session's own diff"). After a commit, and at Stop, they
compare the branch's tracked files with its base (untracked files never count):

| Signal | What counts |
|---|---|
| New dependency | a name added to the dependencies of a `package.json`, `Cargo.toml`, `pyproject.toml` or `go.mod`; a version bump does not count |
| New migration | an added file under a `migrations/` folder |
| New config or agent-rule file | an added `AGENTS.md`, `CLAUDE.md`, `components.json`, `.mcp.json`, `hooks.json`, `.claude/settings.json` or `.codex/hooks.json` |
| New MCP route or ontology section | an added `## ` heading in an `ontology*.md`, or an added file under a `system_mcp/` or `mcp/` folder |
| New top-level area | an added file in a top-level directory, or one directly under `apps/`, `packages/`, `crates/` or `services/`, that did not exist at the base |
| Removed subsystem | 10 or more files deleted; renames do not count |

After a commit with new signals, the agent is asked once to check whether teammates
have a real choice. If they do, it proposes a decision on the thread. It explains
the problem, why it recommends one option over the others and what changes for people.
At Stop it blocks once per set of signals while the work has no proposal. A proposal
the session publishes (`create knowledge/decisions/…` or a document of type
`decision`, with the thread), or a revision of a document (`create knowledge/<id>/revisions`),
is recorded as `proposed: <time>` in the work file and settles
both, including signals that land after it (propose first, then build). `decision: none` in
the work file settles it for implementation details and choices already made. Session
start says to propose first when the work itself is a design choice. A branch with no
signals gets nothing.

`progress: no` in the work file silences the comment nudges and the stop gate (the developer
asked not to post). Inside delivery sandboxes all of this stays off, as every hook does.

## Build and install locally

```sh
v=$(python3 apps/studio/agent-kit/scripts/build_kit.py \
      --out ~/.hamster-oss/agent-kit/pending | python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])')
mv ~/.hamster-oss/agent-kit/pending ~/.hamster-oss/agent-kit/$v
python3 ~/.hamster-oss/agent-kit/$v/scripts/hooks.py install --client claude \
      --url https://<instance>.tryhamster.dev/mcp   # or codex, cursor, antigravity, capy, omp
python3 ~/.hamster-oss/agent-kit/current/scripts/hooks.py doctor --client claude
```

The bundle names no instance, so every instance on a release serves the same bytes.
`install --url` names the instance: it registers it in `instances.json` and, for Capy,
counts it as connected. Without `--url`, install reuses the
one instance the machine already knows (an update) and refuses with `url_required` when it
knows none or several. `check` (offline) and `doctor` report one row per client the kit
ships, each with its installed version, location and exact next step; an unknown client is
`unsupported`, with the supported list. `install` and `doctor` say in `here` whether the
hooks are active in the current checkout and, when dormant, why and which clone would
switch them on. The instance's `read setup` gives the same picture from the server's side.

`install --client claude` adds `~/.hamster-oss/agent-kit/current/claude` as the
`hamster-oss` marketplace and installs `hamster-oss@hamster-oss`; `--client codex` copies
the skill to `~/.agents/skills/hamster-oss` and merges the hooks into
`~/.codex/hooks.json`, keeping the person's own hooks. Codex asks the person to approve
new hooks in `/hooks` once.

## Publish the Capy plugin

Capy adds a plugin from a repository, so the Capy plugin lives in the public repository
`https://github.com/gethamster/hamster-oss-capy-plugin` (`kit.CAPY_PLUGIN_REPOSITORY`). Its
files are the kit's `capy/` folder with the skill and a README, and carry no instance or
secret. After a change under `capy/` or `skills/hamster-oss/` lands on main:

```sh
python3 apps/studio/agent-kit/scripts/build_kit.py --release "$(git rev-parse --short=12 HEAD)" \
      --capy-plugin "$TMPDIR/capy-plugin-files"
git clone https://github.com/gethamster/hamster-oss-capy-plugin "$TMPDIR/capy-plugin"
rsync -a --delete --exclude .git "$TMPDIR/capy-plugin-files/" "$TMPDIR/capy-plugin/"
cd "$TMPDIR/capy-plugin" && git add -A \
  && git commit -m "Kit $(python3 -c 'import json;print(json.load(open("plugin.json"))["version"])')" \
  && git push
```

The plugin's hooks call whatever kit is installed, so an older plugin keeps working with a
newer kit; publish again when the hooks or the skill change.

## Git sign-in

Save the full `read source` response with `hooks.py repos` after sign-in. A GitHub
repository uses the developer's GitHub credentials. Only a repository with
`provider: our_git` needs the kit's helper (decision `c54d5743` section 4). Saving the list
or updating a kit with a saved list configures this entry in the person's global Git config:

```ini
[credential "https://<instance>/git"]
	helper =
	helper = "!python3 \"<home>/.hamster-oss/agent-kit/current/scripts/hooks.py\" git-credential --origin https://<instance>"
```

The empty first value clears helpers set more widely (osxkeychain, `store`), so they never
answer with an old token for this address. Git then runs the helper:

- `get`: returns the stored Git token as HTTP Basic (`hamster-oss` / `hog_…`) with
  `password_expiry_utc`. Before it does, it checks the token with one small request
  (`GET <origin>/git/api/v1/me`); a 401 means revoked or expired. With no live token it
  signs Git in once in the browser: OAuth 2.0 with PKCE, client `hamster-git`, a redirect
  to `http://127.0.0.1:<free port>/callback`, resource `<origin>/git`, scope `git:write`,
  and `label=<host name>`. It prints the approval address on stderr (Git shows it) in case
  the browser does not open, waits up to 5 minutes (`HAMSTER_OSS_GIT_APPROVAL_SECONDS`), and
  checks `state` and `iss`. One approval runs at a time on the machine. So the next Git
  command after 30 days or a revocation opens the browser again, rather than failing once.
  On a machine with no browser it uses the device sign-in (RFC 8628) instead: in an SSH
  session (`SSH_CONNECTION` or `SSH_TTY`), on Linux with no `DISPLAY` or `WAYLAND_DISPLAY`,
  when no loopback port opens or no browser starts, or with `HAMSTER_OSS_GIT_SIGN_IN=device`
  (`=browser` forces the browser). It asks `POST <origin>/oauth/device_authorization`,
  prints the code and `<origin>/device` on stderr, and polls `/oauth/token` with the device
  grant at the interval Studio gives (5 seconds more on `slow_down`) for up to 10 minutes.
- `erase`: forgets the token when it is the one Git says failed. `store`: nothing.
- `HAMSTER_OSS_GIT_NO_BROWSER=1`: never starts a sign-in, in the browser or by device code
  (doctor sets it).

The token is kept in the macOS Keychain (`security`, generic password, service
`hamster-oss-git <origin>`; the value goes on stdin, never on a command line), else the
Secret Service on Linux (`secret-tool`, attributes `service=hamster-oss-git`,
`origin=<origin>`), else `~/.hamster-oss/git-credentials.json` with mode 0600 (a machine
with neither, or `HAMSTER_OSS_GIT_STORE=file`). Doctor's `git` entry names the store.

`doctor` reports, for each instance with built-in repositories, `helper` (configured as above), `token`, `expiresAt`,
`expired`, `expiresSoon` (3 days), and, when the repository list has a `cloneUrl`, a dry
`git ls-remote` of it and `canPush` (Studio's answer to `info/refs?service=git-receive-pack`).
`state` is one of `not_configured`, `not_signed_in`, `signed_in`, `ok`, `expired`, `revoked`
or `ls_remote_failed`, with `next` in plain words. Its overall `ok` needs the helper
configured, not a token: the first Git command signs in. `uninstall` of the last client
revokes the token (`POST <origin>/oauth/revoke`), forgets it and removes the section;
`hooks.py git-logout --origin <origin>` does the revoke alone. The session-start hook says
once when the token ends within 3 days.

## How Studio serves it

Studio embeds these files at build time (`apps/studio/server/src/agent_kit.rs`, which lists
them; a Studio test fails when a file here is missing from that list) and serves, without
sign-in:

- `GET /agent-kit/manifest.json`: `version`, `instance` (`name`, `mcpUrl`, `origin`),
  `bundle` (`url`, `sha256`, `bytes`), `clients` and `minimumClient`, with an `ETag`.
- `GET /agent-kit/<version>/agent-kit.tar.gz`: the bundle, immutable.

The bundle is what `build_kit.py` writes for the instance's public MCP address. The version
is `<Studio source revision, 12 characters>+<first 8 hex of the hash over the source
files>`; `kit.json` holds the clients and minimum versions both read. System MCP
`read agent-kit[?client=claude-code|codex|cursor|antigravity|capy|omp|grok-bot]` returns the manifest with the `install`,
`update`, `uninstall` and `doctor` steps, and the `agent-kit` MCP prompt runs them. The
session-start hook checks the manifest at most once a day and tells the agent to update, without
asking, once per new version; a new Studio release with the same kit files is not an update.

## Test

The tests keep Git config (`GIT_CONFIG_GLOBAL`) and the Git token (`HAMSTER_OSS_GIT_STORE=file`)
in a temporary home, and play Studio's OAuth, revoke and Git routes with a local server.


```sh
python3 -I apps/studio/agent-kit/scripts/hooks_test.py
```
