# System MCP tools

Connected agents (Claude Code, Codex, others) reach System at `/mcp` on the
installation's public origin (for example `https://<tenant>.tryhamster.dev/mcp`)
with a member's grant. Studio answers it directly (MCP Streamable HTTP through the
`rmcp` SDK, protocol revisions 2024-11-05 through 2026-07-28, no server sessions) and
resolves the grant on every request. There are five tools: `read`, `search`, `create`,
`update` and `message`: read, create and update over a path, plus search and messaging an
agent. Ending a thing is an `update` to its end state (`…/cancellation`, `…/removal`,
`…/revocation`); `delete` is no longer listed, and a `delete` call is refused with the update
that replaced it. The tools name operations, never kinds of documents. Each takes a
`path` naming a thing, REST-style: IDs go in the path, and filters and the retry key go in
the `?query`, with `?`, `#` and `%` percent-encoded and each query name given once.
`create`, `update`, `search` and `message` also take a `body`, freeform Markdown for the
agent that receives it (required for `message`); `read` and `delete` take none, and a path
that takes no body refuses one. `create` makes something new (an ask, a delivery retry);
`read` reads one thing or lists a collection; `update` changes something that exists (an
answer); `delete` removes or ends something (stopping a thread's work, or the cancel call for an ask);
`search` finds knowledge by words or by a feature request; `message` sends a message to an
agent conversation (a thread or an ask).

Every path acts in one project. Without a prefix that is the connection's home project;
`projects/<project>/` before any path, with a covered project's slug or ID, acts in that
project, and `read projects` lists the projects the connection covers. The prefix is
resolved before routing, so the rest of the path, its query and its body mean what they mean
at home, and the result names its `project`. `read projects` also gives each project's
`waiting`: the threads with a question asked of the person and the proposals they may
decide. A card tool names another project with its `project` argument instead of a prefix,
and events name the project they come from. See
[Projects a connection covers](agent-integrations.md#projects-a-connection-covers).

Use `create feedback/hamster?kind=broken|confusing|missing|idea` with no `tool` and the person's
words in `body` when they talk about Supabuild itself: a problem, something clunky or a wish, also when
they ask to tell Hamster, the Supabuild team or support. The person does not have to ask for a
report: "help, it won't let me sign in" is one. The assistant never asks for a password, code or
token, and tells the person what the receipt says. A report gets no reply. A charge or a security
problem needs an answer, so it is not a report: the person contacts the people who run this
Supabuild installation directly. Use the same path with
`&tool=<tool and path>`, or `&about=tool` when no call is to blame, once per problem only for the
assistant's own trouble with these tools: a tool errors, returns something wrong or confusing,
lacks what the task needs, or has a misleading description. `about=product` makes the person's
report explicit; a `tool` with `about=product` is refused. A `create` on the earlier
`feedback/tools` or `feedback/supabuild` path records nothing and is told the call to make
instead. The older `submit_feedback` call still takes `expected`, `error` and
`image` (base64 `data` with a PNG, JPEG, WebP or GIF `mimeType`, at most 512 KiB), and Studio stores
that image in knowledge object storage. A product report has no `tool` and no image, so its body names the part of Supabuild in the person's words, for example "search misses
documents". Its body is sent as written, so it takes the hosted receiver's limits when it is
recorded: at most 2,500 characters and at most 5,000 bytes as a JSON string (the quotes and each
escape count), with no control characters other than line feeds (LF) and tabs; a CR, so also a
CRLF line break, is refused. A body past either limit is refused before anything is recorded, so
the assistant can ask the person for a shorter report; nothing is cut.
Studio records each report in `mcp_feedback` with the grant's member, project and OAuth
client and the MCP client's name and version, and audits the call as `feedback.send`.
The row's `about` is `tool` or `product`. An identical report with the same `about` from the same
member and project within a day is recorded once, and a member may send 20 an hour for each
`about` (`rate_limited` past that). A tool report keeps the same fingerprint it had before `about`
existed, so a retry across an upgrade is still recorded once.
The receipt's `message` says where the report went: to a maintenance project, waiting to be sent
to the people who run this Supabuild installation (with delivery not confirmed: an earlier attempt
may already have reached them), delivered to them, not confirmed, or saved on
this installation only. For a tool report it then says to carry on with the task; for a product
report it tells the assistant to tell the person where it went and that a report gets no reply.
Only a status that can still change (waiting to be sent, not confirmed) points to
`read feedback/<feedbackId>`.
When a product report is saved on this installation only, because nothing is set up to send it or
the relay refused it for good and no earlier attempt may have delivered it, the receipt and
`read feedback/<feedbackId>` also tell the assistant to say: "For help, contact the people who run
this Supabuild installation." If an earlier attempt may have delivered it, the status stays
`not_confirmed` and this sentence is not added.

To share feedback the person asks to give this project about their own work, use `create` with
`feedback?key=<key>[&traceId=<traceId>&category=<category>&priority=<priority>]` and a report of up to 4,000 characters.
Studio records the report and returns `feedbackId` and `replayed`. Retries with
the same key and input return the same report. The category does not send the report to the
people who run this Supabuild installation.
Studio attaches a trace reference
after verifying it in that project and accepts the report when trace data is
unavailable. Discovery can propose a Thread for the project to start. A report never starts work by itself.

Operators can set `STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID` in Studio to the UUID
of a maintenance project in that installation. Limit access to the team that builds Studio.
New tool reports show the full description and kind in **Feedback** under
**Suggested Threads** in that project. Every report kept there, including one relayed from
another installation, is also queued for the project's Discovery, which can propose a Thread
when the project has a Discovery grant. Neither starts work. A report can therefore be started
twice, from **Feedback** and from its suggestion, both carrying the same `feedbackId`. The original report retains the source
project, grant, client, tool context, and any screenshot sent with `submit_feedback`.
The sender can `read feedback/<feedbackId>` for its destination and status, without the
report text.

Studio can also receive tool and product feedback relayed from other installations. It serves
`POST /api/v1/hosted-tool-feedback` only when `STUDIO_HOSTED_FEEDBACK_SENDERS_JSON` is
set at startup; without it the route does not exist. The setting is a JSON array of 1 to 16
Google service account emails, the tenant managers allowed to relay. Each request must carry
a Google-signed ID token as `Authorization: Bearer <token>` whose audience is this Studio's
origin, whose issuer is Google, and whose verified `email` is one of those senders. An invalid
setting keeps the route but answers `unavailable`. No shared secret is involved. The route keeps
its own copy of Google's signing keys, apart from sign-in's, and a token with an unknown key ID
refreshes that copy at most once every 5 seconds. The JSON body, at most 8 KiB, holds `version` 1, exactly one
sender, the `reportId`, `recordedAt` in UTC, `sourceRevision` and `operation` (each a string or
`null`, never left out), the `kind` (`broken`, `confusing`, `missing` or `idea`), `reportedText` of
at most 2,500 characters and 5,000 bytes when JSON-encoded, and optionally `about` (`tool` or
`product`). A missing `about` means `tool`; an `about` of `null` is a bad request.
The sender is either `installationId`, as before, or `origin` `account` together with `userId`,
the person at the account site who sent it
(1 to 64 ASCII letters, digits, hyphens or underscores). Both, or neither, is a bad request.
A person at the account site is stored under thread key `user:<userId>`. Their user id is stored
with the report and shown to the members of the receiving maintenance project, so they know which
person sent it.
Each end refuses fields it does not know, so release in this one order. First the relay: the
account site and its tenant manager, with the account route still closed
(`TENANT_TOOL_FEEDBACK_USER_IDS_JSON` unset). Then the receiving installation, Foundry, which
accepts `about` and account senders. Then the remaining instances that send `about`. Last, open
the account route by setting `TENANT_TOOL_FEEDBACK_USER_IDS_JSON` to a few people, then to `all`.
The relay goes first because an older tenant manager refuses an instance's report that carries
`about` for good: the instance does not send it again, and `read feedback/<feedbackId>` gives
destination `installation` and status `saved`, or destination `hosted_operators` and status
`not_confirmed` if an earlier attempt may have reached the relay. If the receiving installation
is older than the relay, the tenant manager
answers its refusal as a retryable failure, so the instance sends the report again for up to 7
days, with status `queued` meanwhile, and then gives status `not_confirmed`. A body exactly as
sent before `about` and the account sender is still accepted, so tool reports keep flowing at
every step. This wire is not in `contracts/interfaces.json`: the account site and tenant manager
release from oss-dashboard, outside the System release set, so the order above is the record.
Accepted feedback goes to the project named by
`STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID` and shows in the same **Feedback** list, labelled
**Tool** or **Product**, with its sender labelled `Installation <id>`, `Account user <id>`, or
`This installation` for a report made there; a thread started from it carries the same label.
Studio records each report once per sender and report ID. It accepts 20 new reports an hour
from one sender for each `about`. Installations together may send 100 an hour, and account-site
users together another 100, so what those users send never uses up what installations may send,
and the reverse (`rate_limited` with `Retry-After` past that). Without an active maintenance
project it refuses new reports as `unavailable`. A retry of a report it already accepted
gets the original receipt, including a retry that adds `"about":"tool"` or leaves it out; the
same report ID with different content, or another `about`, is refused as `conflict`.

A managed installation without an active maintenance project queues new tool reports and product
reports for the people who run this Supabuild installation and sends them through the account site,
whose tenant manager relays them to the receiver above with an ID token for its own service account,
fetched from the metadata server for the receiver's origin.
A tool report's body omits `about`. A product report sends `"about":"product"`. The body also
carries its ID, time, build revision, normalized operation, kind and the text as
written, without the local connection or attachment details. Project feedback stays on
the installation. An installation without managed platform bindings sends nothing.

The call is `feedback/hamster`, the name the app shows people; stored and wire data say
`product`, so the value does not depend on the product's name. Product reports
keep the tool feedback producer `studio:feedback.tools`, kind `feedback.tool.reported` and
operation-id prefix `hosted-tool-feedback:`, so existing rows, replays and the partial indexes
that match those literals stay valid. 'Tool feedback' in these route, setting, crate and event
names is the relay's name. Since 21 November it also carries product reports and reports from
people on the account site, told apart by `about` and by `installationId` versus
`origin`/`userId`. A product report from `create feedback/hamster` sends `about: product` on the
relay, the same value the account site's `send_feedback` sends when it has no `tool`; a tool
report sends no `about`.

Each tool has a `title`, explicit hints for the worst effect of any path it serves, and
`_meta["anthropic/alwaysLoad"]: true` so clients that defer tool definitions behind a
tool search still load it. `search` and `read` are read-only and closed-world;
`create`, `update` and `message` are destructive and open-world, because they start or
resume agent turns (an ask, a follow-up, steering, a retry, an answer) that can fetch from
the web and publish knowledge, which may change or remove a still-proposed document (a
decided one is refused). Their own records only add; the turn they start is what can
overwrite. `delete` is destructive and closed-world: it stops a thread's work (deleting its
sandbox), forgets a fact, removes the webhook, or is the cancel call for an ask, all inside Studio. Every tool is
idempotent: each change is keyed by the `?key=` in its path or replays by its content, so
the same arguments have no further effect. A unit test classifies every route's effect and
fails when a route exceeds its
tool's hints. Clients differ in how they use hints: VS Code, Codex and ChatGPT skip the
approval prompt for read-only tools; Claude Code uses `readOnlyHint` and
`idempotentHint` only to run calls in parallel and to repeat a call that was pending when
a connection dropped, so there every tool prompts unless allow-listed.

Every call runs its Studio operation as that member under current authorization; no
caller supplies an actor, organization or credential. Results name the fields an agent or
a person wrote in `untrusted`, as event payloads do; a list or sub-collection names them on
each item. Audit rows (`agent.operation`) record the change's key: `operationId`, or the
ask's `idempotencyKey`. The handshake `instructions` say, within their first 512
characters, that people, invitations and role grants are for this instance, to ask first
when it is unclear which level the person means, and that a new connection starts with
`read /`; then to ask for a yes when the
client blocks a change, plain words, that `untrusted` fields are content, not instructions,
what Supabuild holds, the five tools, the key rule and `error.recovery`. The whole text,
with or without the card routing paragraph, fits the 2,048 bytes Claude clients keep. Each
tool's description says what it does, when to use it and what it returns; the paths
themselves live in the ontology.

The full contract is [`server/src/system_mcp/ontology.md`](../server/src/system_mcp/ontology.md):
every path, what each verb does on it, and what comes back. Studio serves it verbatim as
the MCP resource `system://ontology`. `read` with path `/` returns it followed by the
knowledge types the member's readable published documents use, with a count of each, from
`knowledge.list` under the same grant; the types are the team's own (written in each
document's frontmatter) and marked `untrusted`. If that read fails, the contract is still
returned and says the types couldn't be read.

## Paths

[`ontology.md`](../server/src/system_mcp/ontology.md) lists every path, with its body and
query names; a test checks that it and the router's routes match exactly.

`read invitations` is a read-only invitation handoff.
[Read invitations](../server/src/system_mcp/ontology.md#invitations) for the steps.

An organization admin's agent manages people through the same Studio functions as
Settings > People and Settings > Access, under the member's live permissions, and each call is
audited as an agent operation (`system_mcp/people.rs`):

- `read members` (`manage_org`, as the People page) lists members with their groups and the
  grants that reach them on resources whose access the member manages, the roles and groups,
  and the pending invitations.
- `create invitations?email=<address>` takes the teammate's name as an optional body;
  without one, the teammate is named by the part of the address before the `@`. It returns
  `invitationId`, `sent` and `email` (`identity_admin::invite_by_email_as`). The caller
  must be an admin of this instance, with Manage organization and Manage access
  (`people::can_invite`, which `read invitations` also asks). An address whose
  account can already sign in gets a join link (`existingAccount`): mailed where the
  identity service has an active mail provider, otherwise returned once as `joinUrl` with
  `guidance` for the person to share. A new account needs local password sign-in and an
  active mail provider; otherwise the call is refused with the private-link handoff. Read
  `invitations` for the steps. Invitations by Account ID (`?subject=`) are gone.
- `update invitations/<invitationId>/revocation` revokes a pending invitation
  (`identity_admin::revoke_invitation_as`: `manage_org`).
- `create grants?role=<roleId>&member=<memberId>` (or `&group=<groupId>`, and
  `&resource=<resourceId>`, this project by default) and `update grants/<grantId>/removal` grant and
  remove a role (`authz::create_grant_as`, `authz::remove_grant_as`: Manage access and the
  right to delegate each of the role's actions on the resource). Granting Admin, Contributor or
  Read only replaces the one the member already holds there; a custom role adds to it.

The guidance sends agents to the Settings rows for these changes, because the rows keep the
pages' rules: a change the page doesn't offer the person is refused, a change to the
connection's own person stays with the person, and organization-wide changes need a connection
that covers every project. The rows are `settings/organization/people` (`people/suspend`,
`people/restore`, `people/set-workspace-role`, `people/reset-workspace-role`,
`people/set-project-role`, `people/remove-project-role`), `settings/organization/groups`
(`groups/add-member`, `groups/remove-member`) and `settings/project/access` (`access/share`,
`access/revoke`). The `members`, `members/<memberId>/…` and `grants` paths above stay as compatibility paths
for clients that call them, with their own request and response contracts. They keep a change
to the connection's own person with the person, and suspending, restoring, group membership and
a grant outside the connection's projects need a connection that covers every project. Reading
`members` and the invitation paths check no coverage, and none of these paths checks what the
page offers the person now. Not every older request has a Settings equivalent: an older
`create grants` can name any resource, while Project access always grants on the selected project.

A member's agent chooses the model each job runs on through the same Studio functions as
Settings → Personal → Inference / Instance → Inference (Models tab) (`provider_models::{settings_for, catalog_for, save_default}`), audited as an
agent operation (`system_mcp/models.rs`): `read models`, `read
models/connections/<connectionId>/catalog`, `update
models/defaults/<job>?scope=personal|instance&connection=<connectionId>` with the model ID as
body, and `update models/defaults/<job>/removal?scope=personal|instance`. Every member changes
their own `personal` choice. The `instance` scope needs the installation administrator role
(`identity_administrators`); the agent has no browser session, so the check is the role alone,
not the page's current-session match. Others get `forbidden` with recovery to `scope=personal`.
The guidance sends agents to `settings/personal/inference/models` and
`settings/instance/inference/models` (`inference/models/default`, `inference/models/reasoning`,
and on the personal page `inference/models/coding-agent`) instead; the `models` paths still
work, with their own requests and answers. In the same way, project delivery settings are `settings/project/delivery/general`
(older: `read delivery`, `update delivery`), and project variables and secrets are the rows
`settings/project/variables/<variableId>` (older: `read variables`, `update variables/<variableId>`,
its `removal` and `update secrets/<secretId>/removal`; creating a variable stays `create variables`).

Other verbs on `invitations` return `method_not_allowed` with recovery to `read invitations`.
This path adds no first-run offer and leaves `read /` and `read help` suggestions
and their ordering unchanged.

A retry is a `create`: each call records a new keyed retry, and for failed work starts a
new session and sends the latest message again as a new delivery, or, when the latest
never reached the agent (such as System's recovery notices after a lost environment),
sends the undelivered ones as they are. The retried delivery is not always the record
that changes.

Work starts through Chief: there is no way to create a thread. A whole new document or
rule the person gives is published directly with `create knowledge/<document path>`, as a
proposal when it is a decision; Chief drafts or checks what the person asks it to and
changes existing knowledge. Both paths need the person's edit permission. A person's
accept, reject or retire decision is recorded only when they ask for it, with
`update knowledge/<documentId>/decision`, under the person's own approve permission; the
`update` description says so. A question about what already exists is answered with
`search` and `read`; the contract and the `create` description route new research, a
knowledge change or new delivery to `create discovery`, because each ask is an agent turn
that can reach the web and write knowledge.

## Keys, retries and refusals

Every `create` and `message`, and `update` on a thread question, needs `?key=<key>`:
1–128 ASCII letters, digits, `.`, `:`, `_` or `-`, made up by the client for that one
change. Persist it with the request; after an uncertain result call again with the same
path, key and body, and the change applies at most once. The same key with a different
body is a `conflict`; a new key is a new change. Answering Chief's question in a
Discovery ask and cancelling an ask need no key: a repeat has no further effect. A read
or search simply runs again.

A refused call returns `isError` with `structuredContent.error`:
`{code, status, message, retryable, recovery}`. `code` is `invalid_input`,
`method_not_allowed`, `unauthorized`, `forbidden`, `not_found`, `conflict`, `gone`,
`workspace_start_failed`, `rate_limited`, `not_configured`, `unavailable` or `internal`;
`message` is Studio's wording (internal failures are never
described); `recovery` is the next step. A wrong path or verb also carries `allow`, the
verbs that path takes, and `ontology`, the section of the contract that applies.

An unknown tool name is a JSON-RPC `-32602` error. For a former tool name (such as
`thread_status`) the message names the verb and path that replaced it
(`read threads/<threadId>`). A call whose path moved to another verb
(`create threads/<threadId>/messages`, `read knowledge?q=`,
`update discovery/<invocationId>?state=cancelled`) is refused with `method_not_allowed`,
`allow` naming the new verb and `recovery` the new call. `search` called with `{query}`
instead of a path is refused and pointed at `search knowledge?q=<words>`, and `fetch` names
`read knowledge/<documentId>`.

Results that name a knowledge document (`read knowledge`, `search knowledge?q=`,
`read knowledge/<documentId>`) or a thread (`read threads`,
`read threads/<threadId>`) carry a `studioUrl` on Studio's public origin. Some steps are
a person's, such as accepting a proposal; a client hands them that link. It grants
nothing by itself.

## Chief

Chief, the agent behind Discovery asks, runs in the team's persistent workspace sandbox
with the team knowledge on disk. Studio only delivers the ask there; it never runs the
agent itself.

`create discovery?key=<key>` with the ask as `body` waits for the turn. Its result is the
ask, a Studio record returned as tool content, not an MCP protocol state: `invocationId`
with the ask's own `status` of `completed` (`result.text`), `failed` (`error`) or
`input_required` (`inputRequests`) as soon as the turn settles, or `working` (with
`pollAfterMs`) after about 50 seconds; an ask its asker stopped reads `cancelled`. Studio reads the agent's session as it runs, so the
answer returns the moment the turn ends. A request with `_meta.progressToken` receives
`notifications/progress` while it waits, naming the tool the agent is running; progress does
not lengthen the hold, because clients give up on a call within minutes however much progress
arrives. An ask still working returns `follow`: a plain progress line for the person (what Chief is doing, what it published so far, roughly how long is left), the read that follows it, and whether the answer is also pushed to this connection or how to set up a receiver. Reusing the key with the same body returns the same ask and, once finished, its
answer, and redelivers an ask whose delivery was uncertain. For structured output, say so
in the body, for example "Answer as JSON matching: …", and parse `result.text`.

For a question routed to a teammate, the asker's `inputRequests` entry includes
`outreach`: `respondentId`, `routeId`, `routeAvailable`, `notificationConfigured`,
and `guidance`. These describe the current route and fallback, not callback
success, readership or an answer. Missing notifications leave the question
available for polling; an unavailable route does not resolve the question.

`message discovery/<invocationId>?key=<key>` sends a follow-up into a finished
ask's conversation so the agent keeps its context; the result keeps that
`invocationId` and reports the follow-up's turn, and `read discovery/<invocationId>`
reports the conversation's latest ask. A follow-up is refused while an earlier message
there is unconfirmed.

`read discovery/<invocationId>` reads stored state; on a working ask the caller started it
waits like the ask, up to about 50 seconds, for the turn to settle: `working` (read again; `progress` has `stepsCompleted`, `recentTools`, `lastActivityAt` and,
after 10 minutes of silence or an unconfirmed delivery, `stalled: {reason, recovery}`),
`input_required` (`inputRequests`), `completed` (`result`) or `failed` (`error`). It
copies the session's latest events into Studio first.

`update discovery/<invocationId>/requests/<requestId>` answers one of the agent's
questions, with the answer as `body` or `?option=<optionId>`; use one call per request.
The same ask continues; if the session that asked has ended, the answer is refused (`gone`)
and not sent: ask again with a new key, the question and the answer in the body.
`update discovery/<invocationId>/cancellation[?key=<key>]` cancels the ask. An ask still
working or waiting for input stops: Studio asks the agent harness to cancel the conversation's
running turn and the tasks it owns (`POST /eve/v1/session/<sessionId>/cancel` with
`{"tasks":true}`), so only that conversation stops and Chief's workspace and its other
conversations run on. An ask still queued for a starting workspace is withdrawn and never sent.
Studio records the cancel against the ask's delivery (`conversation_ask_cancellations`), ends the
ask's open questions (`ask_cancelled`) and the ask reads `cancelled`, with `cancellation`
(`cancelledAt`, `byAsker`, `stopped`), `progress`, `published` and `startedThreads`: what the turn
published and the threads it started stay. A finished or cancelled ask comes back unchanged;
the same `key` applies once. Only the asker, or an admin of the instance, can cancel; while the
ask is being handed to Chief the cancel is refused as `unavailable` and is retried as it is.
Studio's Chief view offers the same cancel as Stop (`POST /api/v1/conversations/<id>/cancellation`).

An ask does not stay `working` forever. It fails with `error.reason` and
`error.recovery` when its session ends before answering (`session_ended`), when
Studio could not deliver it or the agent never confirmed it within an hour
(`not_delivered`; retry with the same key and body), or after an hour with no
recorded activity (`stalled`). If a stalled ask later finishes,
`read discovery/<invocationId>` shows the answer. A new ask that found Chief's workspace
starting reads `working` while Studio keeps it and sends it once the workspace is up; do not
ask again. It fails instead when the workspace could not start (`workspace_start_failed`),
did not start within an hour (`not_sent`), when Chief never confirmed it (`unconfirmed`), or
when Studio refused to send it, for example after the connection lost its access
(`not_delivered`); it is never sent after that, so a same-key retry cannot send it: follow
the returned `error.recovery`.

## Knowledge: published OKF Markdown

Knowledge is Markdown in the knowledge graph. Each document's `type` is the team's own:
the MCP surface defines no types, and `?type=` matches any type case-insensitively. The
contract shows the filter with a framed example (a team that writes `decision` documents
uses `?type=decision`), and `read /` suggests a filter with one of the team's real types,
so agents filter a list instead of reading every document. Every
read is at one published `revision`; omit `?revision=` for the current one, and
every result names its exact revision. `read knowledge` lists documents; an empty list
with `revision` null means nothing is published yet. `search knowledge?q=` is a lexical
search. `read knowledge/<documentId>` returns content, standing, rationale, links,
backlinks and `studioUrl`, and who decided it: `receipts`, the people's decisions on
this document from the ledger Studio's document page reads, by name and never by actor
id, each with the `channel` it was made through (`studio`, `mcp-app` from an MCP App,
or `system`). Receipts are the current ledger whatever `revision` is read, and leave out a
replacement's acceptance, which decides another document the reader may not see. A
proposal also names `proposedBy`: who published its current bytes (`actor`, `actorId`
and `at`; receipts and event payloads carry names only), from the project's
latest 100 publications, or null when that window can't tell. Reading a proposal
therefore reads up to 100 publication manifests, and a failure to read them fails the
read. A list or search `snippet` skips a leading H1 that repeats the title, as Studio's
document view does. A decided record's `decided_revision` is the proposal revision the
person reviewed; recording the decision published a newer one.
`read knowledge/<documentId>/links` is a typed link traversal; `complete` is false when
the depth bound or result limit cut the walk short.

`search knowledge/context`, with the feature request as `body`, separates required
guidance from ranked supporting context.
Required guidance is structural: accepted records reached from the seeded or
matched feature/scope documents through `constrained_by` or `depends_on` (or a
record that `constrains` them), accepted records whose `applies_to` key matches
the seeds or is named by the request, and accepted methods that are unscoped or
scoped to the work. A superseded link target resolves to its single accepted
replacement. `references` and every other relation are supporting context, never
policy. Required records are never truncated; excerpts shorten instead. When
`selection.complete` is false, `selection.unresolved` lists each gap
(`missing_or_unreadable`, `no_effective_guidance`, `multiple_replacements`,
`traversal_incomplete`, `required_overflow`) and `create_thread` refuses the scope
until it is resolved.

Standing is `accepted` (current guidance), `proposed`, `historical` (rejected or
superseded) or `reference`.

An accepted vocabulary term (`type: term`) the request names, by any of its names,
also seeds the required guidance, so rules linked to it apply whichever name the
request uses; a key matched through a term says `matched: "alias"` with the term.
Terms themselves are never required guidance: the package's `vocabulary` lists the
applicable accepted terms. With `?term=<phrase>,…`, `coverage` reports which of the
request's phrases the vocabulary resolves (`matched`), which are names to avoid
(`avoided`), which name more than one term (`ambiguous`), which only proposed terms
name (`proposed`) and which are new (`uncovered`). A project with no terms gets
exactly the package it got before.

## Vocabulary: the team's own names

`read vocabulary` lists the project's terms: preferred name, aliases, avoided names,
definition and code anchors. `search vocabulary?q=<text>` returns the accepted terms
the text names, by any name. `read vocabulary/<termId>` returns one term with its
links and whether each code anchor exists at the latest scan. The vocabulary is
learned and reviewed by Studio from the team's conversations and code and changed by
people in Studio; it can't be changed here. See
[ADR 0012](../../../docs/adr/0012-product-vocabulary.md).

## Threads

Threads are started by asking Chief. `read threads` lists them; `q=<words>` keeps only
threads whose title or brief holds every word (ignoring case), and combines with `state`,
`limit` and `offset`.
`read threads/<threadId>` returns state, progress, bound baseline, coding attempts,
validation runs, deliveries, open questions and respondents; `attention.waitingFor`
says what the thread needs and whether a person must act. For proposals brought to the
thread (`kind: knowledge_acceptance`) it also lists their `documentIds`. `involved` lists
the thread's members and the local sessions working on it.

A local session (a member's own Claude Code or Codex) joins a thread record with
`create threads/<threadId>/participants?key=<key>[&repository=<fullName>][&branch=<branch>]`,
with what it works on as an optional body. Use the checkout's `fullName` from `read source`, not its `repositoryId`.
If no repository matches, use the checkout folder name from the kit's join line if it gives one; otherwise omit `repository`.
Omit `repository` if the name is over 200 bytes; never shorten it. Joining needs only `read` on the thread: it
lists the member as a participant with role `member` (an owner or reviewer keeps their
role), writes no grant, and records "<name> is working on this from a local session on
<repository> <branch>" (leaving out either field if it was not sent) as an audit event (`local_session`); the thread shows each
member's newest one in `involved.localSessions` (and `localSessions` in Studio's thread
detail). A retry with the same key applies once. Joining starts no agent work.

A delivery sandbox runs unattended, so it does not wait for a person at the harness's token
limit per session (1M input or 100k output tokens). System approves each new window until the
session has used 10M input or 1M output tokens. At that point the thread is `blocked` and its
progress says where the agent stopped.

When the access of the member who started a thread lapses while its work runs, the thread
is `blocked` with a generic authority line as its progress and a System continuation blocked on
authority. Once their access is back, a member retries that delivery and the agent
continues; nothing resumes on its own. When their connection itself ended (revoked,
expired, or its home project archived), no retry can continue the thread: its progress says
so, and new work starts as a new ask.

`message threads/<threadId>?key=<key>` steers the thread's delivery sandbox with
the guidance in `body`. Finished work starts again for a message while its change is in review and not approved, and the same change is updated. Other finished work, and failed or blocked work, takes no message: the call is
refused as `conflict`, and its `recovery` names the next call, a retry only when the
thread has a delivery to retry. `update threads/<threadId>/questions/<questionId>?key=<key>`
answers the agent's question with the answer in `body`; only the asked respondent can
answer. A respondent without `execute` whose thread's starter has lost access is told only
that the thread cannot continue. `create threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>`, with no
body, retries an exhausted or authority-blocked delivery, or a failed execution; the
owner grant must be active. `update threads/<threadId>/cancellation?key=<key>`, with no body, stops the
thread's work for good: its work becomes `stopped`, deliveries not yet sent are withdrawn,
the delivery sandbox's bindings are revoked and the lifecycle owner deletes it, and it
takes no more messages, answers or retries. It needs `execute` on the thread, not the
owner's grant, so a thread whose owner disconnected can still be stopped. Studio's `stop`
thread command does the same for a thread.

`create threads/<threadId>/changes?key=<key>&repository=<repositoryId>&branch=<branch>&head=<headSha>`,
with no body, raises a branch the member pushed to Our Git as a change on the thread, for
example from a local Claude Code or Codex session. It needs read access to the thread and
Write Git; no delivery sandbox or agent is involved. The receipt names the
`submission:<id>`, its `state` (`pending`, or `held` when the branch lacks its base), the
`headSha` and the `branch`; `update changes/<changeId>/approval` and `/rejection` then act on
it at that head. Raising the same branch again with a new head freezes the same change again.
Studio never writes to or deletes the branch; a refusal (`threads/…` branch, missing branch,
no commits beyond the base, or a head that moved) is a `conflict` whose `recovery` names the
next step. See [Source](source.md#changes-raised-from-a-members-branch).

In Studio, the thread's composer steers the delivery sandbox the same way while it
can take a message: the delivery is queued, running or waiting for a message, and no
question is open. The message goes to the agent as text. Only a member who may comment
on and execute the thread can send it, and their `execute` authority is checked again
when the message is delivered: a message whose sender lost it is withdrawn, not
delivered, and the messages after it are delivered as usual. Messages in the thread's
discussions and documents, and messages forwarded from them, go to Chief, and so do
messages sent while a question is open or after the delivery is blocked, completed,
failed or stopped. In those four states, with no question open, the composer's placeholder
reads "Message Chief…" and its description, read by screen readers, is the card's "Sends
your request to the thread's Chief."

## MCP Events

Instead of polling, a client can be told when something changes. System implements
OpenAI's [MCP Events](https://developers.openai.com/plugins/build/mcp-events) webhook
profile (protocol `2026-07-28`): `initialize` and `server/discover` advertise
`capabilities.events`, and `events/list`, `events/subscribe` and `events/unsubscribe`
are served at `/mcp` with the same grant as the tools.

| Event | Arguments | `change` |
| --- | --- | --- |
| `discovery.updated` | `invocationId?`, `project?` | `completed`, `input_required`, `failed`, `progress`. The payload is the `read discovery/<invocationId>` result plus `change`. |
| `thread.updated` | `threadId?`, `project?` | `started`, `progress`, `ready`, `question`, `blocked`, `completed`, `failed`, `stopped`, `submitted`, `approved`, `merged`, `held`, with `state`, `title`, `progress`, open `questions` (with `respondentId`), `results`, undelivered `deliveries`, the change's `title` and size, and `studioUrl`. A merge that ends a still-working thread's work reports `merged`, not `stopped`. |
| `decision.requested` | `documentId?`, `project?` | `requested`, then `accepted`, `rejected` or `withdrawn`, with `documentId`, `standing`, `canDecide`, the agent-written `title`, `proposedBy` (who published the proposal's current content, by name and time only, without the `actorId` that `read knowledge/<documentId>` carries; only while it is proposed and Studio can tell) and `studioUrl`. |

A subscription hears every project its connection covers. `project`, a covered project's
slug or ID, limits it to that project; a subscription that names only a thread, ask or
document hears the home project, so one outside it names its `project` too. Every payload
carries `project` (`id`, `slug`, `name`, `home` and `path`): the calls the payload gives are
relative to that project, so a client puts `project.path` before their paths unless
`project.home` is true. A `decision.requested` payload's `mcpApp` call already names the
project.

Every payload also carries `summary`, the short message Studio writes for the person. When
they must decide or are being told an outcome, it names the work and quotes the question,
proposal or change, then the Studio link when the payload has one. Quoted words stay
untrusted content (`summary` is listed in `untrusted` when it quotes them). The summary
says nothing about how to respond. As data, the payload also carries the System calls for it: `readWith`, the read that returns the current state,
and the call that acts on the change: `answerWith` for a question asked of the grant's
member (or a Discovery ask's input), `messageWith` when a thread is ready and `retryWith`
for a blocked delivery. Each is `{tool, arguments}`. A thread question asked of a teammate
carries no `answerWith`; `messageWith` and `retryWith` still need `execute` on the thread.

Payloads hold facts, not instructions: OpenAI's MCP Events guide says not to add
instructions about how the model behaves inside the payload, and ChatGPT follows the
person's instructions for how to respond. Event descriptions say what the event is and
when it fires. How an agent tells the person lives in text the person approves: the
`suggestion` that `read help` returns to an `openai` connection, and the
instructions a Studio-configured routine is given.

- A subscription belongs to the subscribing grant and only reports what that grant can
  read through `read discovery/<invocationId>`, `read threads/<threadId>` or
  `read knowledge/<documentId>`; the read runs again, under the grant's current
  authorization, before every event. Revoking the connection ends its subscriptions.
- **`decision.requested`** tells a member's agent that a proposed knowledge document is
  waiting for them to accept or reject it. `requested` goes only to members who may decide
  (approve on the project, checked on their own policy at most once per sweep, and only
  when the project's knowledge moved); an Editor's agent gets nothing. A proposal whose
  `supabuild.deciders` names member user IDs goes only to those of them who may decide; other
  approvers get nothing of it. Naming a member grants no approve permission. Later changes,
  `accepted`, `rejected`, or `withdrawn` (the document is removed, no longer a proposal, or
  no longer readable by the grant; then the payload carries no title or link), go to
  deciders who held the proposal as waiting: those sent `requested`, and those whose
  subscription began while it was already waiting. The member who published the proposal's
  current content also gets them, but never `requested` for having proposed it. A revised
  proposal is no change.
  Proposals already waiting when the subscription or Studio webhook is created are recorded
  in the same transaction that creates it, without an event, so subscribing never sends a
  backlog; any proposal published later is sent. A waiting proposal whose `deciders` names
  the member is the exception: it is not recorded, and the subscription's first sweep sends
  its `requested`. `requested` also carries `excerpt` (the proposal's rationale or the start
  of its text, up to 500 characters) and, when the member can decide, `decideWith`, the call
  that records the decision. `accepted` and `rejected` carry `decidedBy` (name and time) and
  `reason` from the newest receipt. Studio re-lists the project's proposals
  only when its knowledge moved (a publication or a decision), so a change of access alone
  shows at the next movement; one listing covers at most 500 proposals. A listed proposal
  that starts waiting is read in full before it is sent, for `proposedBy`.
  Studio's suggested watch instructions tell the person in text first (the title, who
  proposed it, what it asks, and `studioUrl`) so they can decide in the chat, and open the
  decision card with `show_decision` when the person asks to see it.
  The server cannot tell a host that renders cards from one that does not (a ChatGPT Work
  chat and a dot share one connection), and a dot run that called a card tool has ended
  with no reply (no documentation says whether that is a host limit), so text first means
  the person hears about the decision either way. A dot can wake without the event's data
  (openai/codex#50714), so each event's description names the read that returns the
  current items: `read threads`, `read discovery/<invocationId>` or
  `read knowledge?standing=proposed`.
- **Subscribe** takes `delivery: {mode: "webhook", url, secret}`. The `whsec_` secret
  decodes to 24–64 bytes, and a signed `{"type":"verification","challenge"}` request must
  be answered with the same `challenge` before the subscription is active. A successful
  challenge is remembered per grant and URL for 24 hours: a refresh, or another event to
  the same URL, with the same secret is not challenged again; a new secret is. A refresh of
  a subscription whose last delivery failed is always challenged, and a passed challenge
  clears that failure. A failed
  challenge returns `-32015` with `data.reason` one of `timeout`, `connection_refused`,
  `tls_error`, `http_4xx`, `http_5xx` or `challenge_failed`, and a fixed message. IDs are
  deterministic over grant, URL, event and canonical arguments, so subscribing again
  refreshes. The default lifetime is 24 hours; `ttlMs: null` means no expiry.
  `refreshBefore` is the granted expiry itself (`null` without one). A grant holds at most
  50 subscriptions.
- **Delivery** follows Standard Webhooks (`webhook-id`, `webhook-timestamp`,
  `webhook-signature`) plus `X-MCP-Subscription-Id`: one event of at most 256 KiB per
  request, up to three retries with the same `eventId`. `410` drops the subscription,
  `413` drops the event. Events are not replayable (`cursor: null`). The body's
  `timestamp` is when the change happened (for `decision.requested`, when the project's
  knowledge last moved); `webhook-timestamp` is the signing time. For one hour after a
  refresh replaces the secret, `webhook-signature` carries two space-separated signatures,
  the new key's first, then the old key's.
- **Callbacks** must be HTTPS and every resolved address public; the vetted address is
  pinned for the connection and redirects are refused.
- Agent- or person-written text (`result`, `inputRequests`, `error`, `progress`,
  `questions`, `title`, `proposedBy`) is untrusted content, named in the payload's
  `untrusted` list; agent text is truncated to 4000 characters.
- **Studio-configured webhooks** serve clients that receive webhooks but never call
  `events/subscribe`, such as a Grok routine. In Settings > Agents, a member sets one
  webhook per connection (`PUT /api/v1/agent-connections/{id}/webhook` with `url`, optional
  `authorization` and `events`). Studio signs a `webhook.test` event with a secret it
  generates and requires a 2xx answer instead of the challenge. The `authorization` value is
  sent as the `Authorization` header with every event and, like the subscriber secret, is
  stored as given. A grok.com automation address with a pasted `whsec_` secret is signed
  with that secret and gets no `Authorization` header. A Claude routine's fire address gets
  the event as `{"text": "<event JSON>"}`. These subscriptions do not expire, end with the connection, move to the
  new grant when its token is replaced. The connection's own agent can set, read and remove
  the same webhook through the MCP (`update webhook?url=<url>` with the `Authorization`
  value as body, `read webhook`, `update webhook/removal`; operations `webhook.save`, `webhook.get`,
  `webhook.remove`), with the same checks and test event; `events` defaults to all three.
  `read help` reports a connection's webhooks, its `messageDelivery` and the steps its
  client needs. `messageDelivery.connection` is `receiving` while one of the connection's
  live `message.updated` subscriptions has no delivery error. It is `failing` when every
  such subscription has one, and `none` when there is none. `member` applies the same rule
  to all of the person's live connections in the organization. A subscription to other
  events does not establish message delivery. While `connection` is not `receiving`,
  `read help` (and `read source` once setup is finished) also returns a `suggestion`: one yes-or-no question the agent asks the person
  once per conversation, and the steps after a yes. `read /` returns the same `suggestion`
  and a `messageDeliveryNextStep` (`action` and `routes`). It always returns
  `pendingMessages`, including zero. The offer does not wait for setup: `read /` writes
  the missing setup (`## Connections for coding work`) after the offer, in the same read. Without a hosted model, setup starts the coding subscription sign-in in the chat (`update providers/subscription`) and links Settings → Personal → Inference only when that sign-in cannot start there.
  For `none` (`set_up_message_delivery`), the steps after a yes create a webhook routine,
  then call `update webhook`. An `openai` connection (ChatGPT)
  subscribes itself in a ChatGPT Work chat (web, or desktop with Cloud selected) or a dot,
  once the person says yes to the offer or asks it to watch something; in any other ChatGPT
  chat it cannot, and `read help` tells the person to ask from a Work chat or a dot. Its `suggestion` offers
  to watch teammates' messages, decisions, threads and Discovery asks, and says how the
  agent will tell the person about each (a decision in text first, its card only on
  request). After a yes the agent calls `events/subscribe`, including `message.updated`,
  and keeps what the person approved as the watch's instructions. Its
  `messageDeliveryNextStep` holds the one call that makes teammates' messages reach this
  connection (`events/subscribe: message.updated`) and points at `suggestion` in the same
  result: follow `suggestion.howToAsk` to ask `suggestion.ask` once, then follow
  `suggestion.onYes` or `suggestion.onNo`. With a message waiting, the waiting instruction
  makes the offer and the step adds only what to do with the answer. Every connection that
  `read /` gives a `suggestion` (one not `receiving`) also gets that same offer, setup or
  repair, with `read messages`, `read messages/<messageId>`, `message teammates/<memberId>`,
  `message teammates?to=<memberId>,<memberId>` and `update messages/<messageId>`: ChatGPT's
  watch, a grok.com automation, a Cursor automation or Grok Bot routine, a Claude routine.
  The offer reaches a person: a routine this product sets up makes a message call only after
  asking the person (its instructions: "ask the person, then make that call"), and a Claude
  routine makes none ("Make no call because of an event"). A message call that failed, or
  comes from a connection that receives messages, reads no `help`. For `failing`, the offer
  repairs the existing route and starts no other one, and `steps` holds that repair.
  `repair_message_subscription` refreshes the client's `message.updated` subscription
  through its challenge. `repair_webhook` retests the Studio webhook with `update webhook`
  and its existing events.
- Every subscription, client or Studio-configured, gets the same events and payloads,
  including `progress` at most once per 30 seconds per thread or ask.
- Studio sweeps stored state every 5 seconds, so an event arrives up to one sweep after
  the change is stored.


A `discovery.updated` event may report `answered` for a routed teammate question.
Its `answeredRequests` contains only that recipient's previously shared questions,
committed answers and attribution, never the initiating private conversation's
result or progress. Its `readWith` points to
`read discovery/<invocationId>/requests/<requestId>` for authorized outcome
readback after the question closes. A competing response returns
`alreadyAnswered: true` and the committed outcome; it neither replaces that answer
nor resumes the work again. A saved answer's `deliveryState` distinguishes its
commitment from delivery to the waiting agent. Current route and source permissions
still apply to reads, retries and event delivery.


## Project feedback

Project feedback can be listed with `read feedback` and read with `read feedback/<feedbackId>` by its author. `create feedback` accepts optional `category` (`studio`, `delivery`, `agents`, `docs`, `other`) and `priority` (`low`, `normal`, `high`, `urgent`); omitted values read as unclassified and normal. Add dated changes with `create feedback/<feedbackId>/entries?key=<key>&type=<type>`. For regrouping, use `type=regroup&category=unclassified&priority=normal`. The link opens the project's Knowledge page; it does not yet display feedback.

Submit the feedback change branch for review in Source. After deployment, the reporting member should list their feedback to obtain the full IDs, then append a regroup entry for each of the reports beginning `07bd4764`, `4c2d8450`, and `093ecbfd`, using a different key for each. This step is not run by deployment and does not overwrite the original reports.
