# External agents

Studio owns the human identity, project grants, shared work, documents, and delivery decisions, and serves System MCP at `{STUDIO_PUBLIC_ORIGIN}/mcp`. Adam owns sessions. The System repository composes those services; its earlier dashboard is not the current workspace.

The native `system-agent` application supplies Chief, the agent in a thread's delivery sandbox, skills, memory,
and continuing coordination. Browser conversations already use Adam sessions,
history and streaming; connectivity alone does not supply those intelligence
capabilities. New qualified conversations select their configured application and
runtime. Existing conversations retain their execution owner and history.
An organization Chief conversation can begin before a repository is connected;
delivery requires an explicitly authorized project with a backend binding.

## Connection boundary

The current workspace exposes **Connect your agent** in its main conversation and **Agents** in personal settings. Users keep their existing Studio account and project permissions across connections. Each connection has a home project and can cover further projects of the same organization, which the member chooses at consent and changes in **Agents**; its token cannot select another actor or organization, or a project it does not cover. Multiple connections do not create people or workspaces.

Studio issues hashed, expiring access tokens after its existing session and CSRF checks. OAuth clients use authorization-code flow with S256 PKCE, exact registered redirect URLs, explicit project consent, and an MCP resource binding. The installation's identity service remains the identity authority; Studio, not that service, is the authorization server for MCP. Claude, OpenAI, and Grok are client choices, not alternate identity providers. Internal model credentials remain separate.

Studio resolves the external credential on every MCP request; nothing is kept between requests. Every tool operation rechecks the grant and live resource policy in Studio and is audited as `agent.operation`; private thread and document permissions still apply. Browser cookies are never accepted as MCP credentials, and browser requests from another origin are refused. Reconnecting replaces the grant, and revoking removes further agent access. Work already accepted by an owning delivery service remains subject to that service’s lifecycle and permissions.

An active external turn retains its admitted actor and grant. Adam rejects steering from a different actor or project without stopping the admitted turn, and records `delivery.rejected` in the existing session stream with the stable delivery IDs, current turn ID, and `actor_scope_conflict` reason. Studio correlates that receipt to the sender and asks them to wait for the active turn before sending again. Rejected text never reaches the model or its tools.

## Projects a connection covers

A connection acts in one project per call. Its home project is `agent_connections.project_id`; each further project the member chose is a row in `agent_connection_projects`, in the connection's own organization. A connection made before this covers its home project only.

- A path acts in the home project. `projects/<project>/` before any path, with the project's slug or ID, acts in that covered project, and `read projects` lists the covered projects the member can read now. Each call names its project: Studio keeps no MCP sessions, so there is no current project to switch, and one chat's calls never retarget another's.
- Studio resolves the named project to a per-request grant (`agent_access::grant_in`), then runs the call exactly as a connection made for that project would: the same policy checks, audit resource, links and idempotency keys. Coverage is not permission: every call still checks the member's live policy on the project. A project the connection does not cover is `not_found`, whatever the member's own access.
- Stored work keeps its own project. A thread, a Discovery ask and a native session re-read their grant in the project they belong to (`agent_access::active_grant` with that project, `conversation_grant`, `team_work::thread_grant`), not in the connection's home project. A team workspace still admits only its own project (ADR 0006), so one Discovery ask cannot reach another project; work across projects is several single-project calls that the client's model coordinates.
- The member sets the further projects on the consent page, when creating a token, or under **Agents** (`PUT /api/v1/agent-connections/{id}/projects`, audited as `agent_connection.projects`). Removing a project refuses its next call. Replacing a token keeps the projects.
- An agent never adds an existing project to its own connection. That endpoint takes the member's browser session, not an agent token, because the member chooses what their agent reaches: an existing project holds work and text the member did not consent to share with it. A refusal for an uncovered project, and `create source/project` for a project that already exists, give the agent the exact page, `{origin}/#settings/agents`. The one exception is a project the agent itself creates with `create source/project` (organization admins): `agent_access::cover_created` adds it to the creating connection in the same transaction, audited as `agent_connection.projects`, because a new project holds nothing to protect from it. It still checks the member's read permission there and the covered-project limit.
- A wider connection has a wider reach: text an agent reads in one project can steer what it does in another, with the member's permissions in each. The consent page says so.
- Events come from every covered project. A subscription, or a Studio-configured webhook, observes each project the connection covers under that project's own grant and the member's live policy there (`events/sweep.rs` `Scopes`); `arguments.project` (slug or ID, stored as the ID) limits it to one project, and a subscription that names only a thread, ask or document observes the home project. Each payload carries `project` (`id`, `slug`, `name`, `home`, `path`), and its `readWith`, `answerWith`, `messageWith`, `retryWith` and `decideWith` paths are relative to that project. A subscription keeps one `observed_through` cursor: changes are read oldest first across its projects, so the cursor is the earliest point every project was observed through, and it does not advance past a project that could not be read. A project added to a connection is heard from the next sweep on: a `decision.requested` subscription first records the proposals already waiting there without delivery (`sweep.rs` `start_from`), as a new subscription does, so they do not arrive as a burst. A project removed from a connection is no longer observed.
- MCP Apps card tools (`open_decisions`, `find_decisions`, `show_decision`, `capture`, `show_thread`, `get_guidance`) and the card-only actions (`decide_proposal`, `submit_change`, `approve_change`, `ask_for_changes`) take an optional `project`, resolved exactly as the path prefix is (`SystemMcp::named`). The result names the project in its structured content and in the card's widget `_meta`, and the view sends it back on every follow-up call (`mcp-apps-cards.mjs` `inProject`). A card's one-time approvals are minted and spent under the named project's grant, so an approval from one project's card is refused in another.
- `read projects` also says what waits for the member in each project (`system_mcp/overview.rs`): threads with an unanswered question asked of them, and proposals they may decide. Thread questions are one query and one authorization batch for all projects. Proposals are listed only in projects with published knowledge, eight at a time within four seconds, under each project's grant; a count that was not read is `null` and `waitingComplete` is false. It is a read: every change still names one project.

## Configuration

Configure these values privately; never put access tokens or service secrets in a repository or browser bundle. System MCP and its OAuth resource (`{STUDIO_PUBLIC_ORIGIN}/mcp`) need no setting of their own, and MCP clients can register themselves.

| Setting | Purpose |
| --- | --- |
| `STUDIO_AGENT_OAUTH_CLIENTS_JSON` | Optional array of verified clients: `client_id` (not starting with `dcr_`), `name`, `provider` (`claude`, `openai`, `grok`, `other`), and exact `redirect_uris`. |
| `STUDIO_AGENT_OAUTH_REGISTRATION` | `open` (default) or `off`. Off, only configured clients can connect: `/oauth/register` refuses, metadata omits `registration_endpoint`, and earlier registrations can no longer start a connection. Any other value fails startup. |
| `STUDIO_HARNESS_SERVICE_SECRET` | Private service authentication shared with Adam. |
| `ADAM_STUDIO_SERVICE_SECRET` | Same private service secret. |
| `ADAM_STUDIO_TOOLS_URL` | Private Studio origin accessible only by trusted services. |
| `STUDIO_MEDIA_LINK_KEY_VERSION` | Optional key version for member-scoped media links, a whole number of 1 or more (default 1). Raise it by one to rotate the link key; links signed with the version before keep working until they expire. |

The authorization server publishes `/.well-known/oauth-authorization-server`, `/oauth/authorize`, `/oauth/token`, and `/oauth/register`. The protected-resource metadata is served at `/.well-known/oauth-protected-resource/mcp` and, for clients that probe it, `/.well-known/oauth-protected-resource`. It does not offer refresh tokens. A compatible client may instead use a manually issued access token. Settings display native OAuth as unconfigured when that provider has no configured client.

**Member-scoped media links.** A read result can give a connection a link to one media file, `/m/<mediaId>/<rendition>/<expires>/<signature>` on the Studio origin, so a client without a Studio session can show or download it. A link is issued to the member through that connection and lasts at most 24 hours. Its signature is an HMAC-SHA256 under a key derived from `STUDIO_HARNESS_SERVICE_SECRET` for the current key version; Studio keeps the member and connection in a record the signature names. Every fetch checks again that the link has not expired, the connection is live and covers the item's project, the member can still view a thread, change or release the item is attached to, and the item is not deleted. Any failure is a bare 404. Each fetch of a known link is audited as `media.link_fetch` under the member and the connection. Studio's proxy sends `/m/` to Studio as reads only, without cookies or credentials. A forwarded link reaches that one file only, as the member, while the member keeps access and until it expires.

`/oauth/register` is dynamic client registration (RFC 7591), open to any MCP client, because registering grants nothing:
- Every registration is a public client: no secret, S256 PKCE, `authorization_code` only, scope `system:access`. Requested secrets, refresh tokens and other metadata are replaced or ignored in the response.
- Redirect URLs must be exact HTTPS or loopback HTTP URLs, at most 10.
- A connection still needs a signed-in member to choose its projects on Studio's consent page. That page marks the client unverified, since it chose its own name, and shows the host it will return the member to.
- An unused registration lapses after one day, and a used one 90 days after its last token exchange. Unused registrations are capped at 1,000, and registration has its own rate limit (10 a minute per caller, 60 overall), separate from sign-in.

A client may instead use a Client ID Metadata Document (draft-ietf-oauth-client-id-metadata-document): its `client_id` is the HTTPS URL of a JSON document that names it and lists its redirect URLs. Claude Code uses `https://claude.ai/oauth/claude-code-client-metadata`. The metadata advertises `client_id_metadata_document_supported` while registration is `open`; with `off`, documents are refused too.
- The URL must be canonical HTTPS with a path, at most 512 characters, with no credentials or fragment, and must not name `localhost` or a private, loopback, link-local or other non-public address.
- Studio resolves the host once and refuses it unless every address is public, then connects only to those addresses: no proxy, no redirects, 5 seconds, a `200` answer served as `application/json`, at most 5 KiB, one JSON object. Fetches are limited to 10 a minute per document host and 60 overall.
- The document's `client_id` must equal its URL. It must not contain a `client_secret`, must allow the `none` authentication method, and its `grant_types` and `response_types`, when given, must include `authorization_code` and `code`. Its redirect URLs follow the registration rules above. A loopback HTTP redirect it lists also matches on any port (RFC 8252 §7.3), since the document cannot know the port a local client listens on; every other redirect must match exactly.
- Only the URL's owner can publish the document, so the consent page shows its `client_name` without the unverified warning, together with the publishing host and the host it returns the member to. The account server applies the same rule.
- A valid document is kept with registrations, under the same lapse rules and cap, and read again when its copy is over an hour old. Classifying an existing connection uses the stored copy and never fetches.

With the dedicated identity service, a member who is not signed in goes straight to sign-in, which returns straight to that consent page; Studio accepts its own `/oauth/authorize?…` path as a return destination, checked when the sign-in starts and again when it completes. Other sign-in modes open sign-in beside the page and the member continues there.

A member who instead sets a password from a reset link or an invitation, in the same browser and within the ten minutes that sign-in lasts, also returns once to that consent page. This holds even if they left the page and reset from the home page in that time: it is their own browser's approval, and the page still asks before anything connects. In another browser, or after the ten minutes, they land at the home page and open the agent's link again. A sign-in that continues to another provider (`/auth/login?request=…`) is not resumed this way.

For a signed-in member, `GET /oauth/authorize` validates the request and opens
`/agent-consent`, which uses the shared product picker and buttons. The original
public OAuth parameters travel in the URL fragment, not in asset requests. The
page reads server-validated client, project and CSRF data from the same GET
endpoint with `Accept: application/json`; reading that view grants no access.
Approval still uses `POST /oauth/authorize`, with current session, CSRF, project,
redirect and PKCE checks unchanged. Cancellation uses the same endpoint and
validated redirect without granting access. The consent surface denies framing
and referrers, and an expired session returns through the original validated
sign-in route. Every authorization redirect, approved or cancelled, carries
`iss` with the metadata's `issuer` (RFC 9207), and the metadata advertises
`authorization_response_iss_parameter_supported`.


Public installation routing must preserve the authenticated Adam ingress and keep downstream services private. Publishing Studio OAuth authorization endpoints through the approved ingress requires explicit installation composition; adding these routes does not by itself expose another public service. Production composition and the System readiness gates remain required.

## Shared workflow

System's MCP tools (see [agent-workflow-protocol.md](agent-workflow-protocol.md)) call Studio's owning operations under the member's grant: `create`, `read`, `update`, `delete`, `search` and `message`, over paths from [`ontology.md`](../server/src/system_mcp/ontology.md), including `discovery`, `threads`, `knowledge` and the read-only `invitations` handoff. Discovery asks go to Chief, which runs in the team workspace sandbox; knowledge is read, a person's own new document or rule is created directly, as a proposal when it is a decision, changes to an existing one go through Chief, and a decision is recorded only when the person asks, under their approve permission; threads are followed and steered. Studio never runs an agent itself.

A completed thread's `read threads/<threadId>` (and `show_thread`) result shows the delivered work to the assistant. After the status text comes the newest sandbox generation's walkthrough, in order: for each image, a text block with its caption (the delivery agent's text, quoted, with a pair's side first, as in "Before · …"), then the image as its own JPEG image block. Nothing is drawn into the pixels. claude.ai keeps about 150,000 characters of a tool result, and one raw 1 MiB PNG in base64 runs to about 1.4 million, so the images share a 64 KiB budget: each is scaled to fit 1024×1536 whole, never enlarged or cropped, then reduced in quality, then in size, until it fits its share. An image that can't fit is left out, and the images stop at the first one that would take the result over 150,000 characters. An image that can't be read, or decoded within 4096×16384 pixels and 192 MiB, is left out and the others stand. Studio reads the stored images only for a member who can read the thread, under the same `read` check as `/api/v1/threads/{id}/screenshots/{screenshot}`. The status also carries `pullRequest`: the pull request the delivery opened, otherwise the last pull request URL in the agent's summary whose repository is linked to the project, and a `url` for each app preview the person can open now. Any member who reads the thread gets that address, without `git_read` on purpose: its summary and progress text already show it. A walkthrough item never carries a URL: ChatGPT renders an image URL the model writes only when OpenAI's crawler has seen it in public, and the stored images need a Studio session, so the images reach the model only as image blocks and the card only as widget-only data. `thread.updated` events carry the pull request and preview links as text, and no images.

The `show_thread` card also shows a delivered thread's walkthrough, from widget-only `_meta["supabuild/walkthrough"]` (each image a JPEG `data:` URL with its caption, never a URL), and its change (`sourceChange`). Inline, it is the thread's status in the decision card's anatomy: the title with its status pill on one row, a muted line with the stage, screenshots and files changed, up to three thumbnails, then at most two actions picked by the change's step: Submit for review, Approve and merge, Open pull request or Open in Releases, and Open preview while a preview opens (the preview carries a `url`). Submit and Approve show only while the card holds that step's one-time approval (`_meta["supabuild/approval"]`); without it the card offers the change in Releases. The approval gates the card's buttons only: the model itself can take the same steps by path (see "Source changes by path" below). Its title opens the thread in Studio. Fullscreen adds the walkthrough at full size, the change's details and a composer: an open thread's agent takes a message (`message threads/<threadId>`), and a finished thread asks Chief for a follow-up thread (`ask_for_changes`). The card then says only that Chief has the request: Chief starts the thread under Studio's own delegation rules, which can refuse, for example while the member has several active connected clients to delegate under.

The branch-agent example qualifies the adapter locally while the native System agent owns the application runtime. Its model tool set disables ambient shell, filesystem, web, and subagent tools. Connector discovery also rejects; document operations and delegated workflow calls use the existing Studio authorization boundary. Publish reusable Adam transport/protocol changes and Studio integration changes through their owning repositories, then coordinate native-agent adoption before changing an installed runtime.

Mutation callers retain the same operation ID after a timeout or lost response. A changed request needs a new operation ID. Document editing requires the observed sequence and an unambiguous text match; stale changes return a conflict rather than replacing concurrent work. An artifact, preview, or release exists only when the owning service returns its real reference and evidence. An unconnected project can collaborate but cannot claim a completed build.

## MCP Apps cards

Every connection sees the five path tools (`read`, `search`, `create`, `update`, `message`). `submit_feedback` and `delete` are no longer listed: tool problems are `create feedback/tools`, and ending a thing is an `update` to its end state; a client that still calls either is served or told the replacing call. A card host's connection also sees seven card tools (`open_decisions`, `find_decisions`, `show_decision`, `capture`, `show_thread`, `get_guidance` and `show_message`) and the MCP Apps resource `ui://supabuild/view-v1.html` that renders them. Each card tool's title is a short action, for example "Open decision" or "Capture to Studio", except `open_decisions`'s: every card host's `tools/list` titles it "<organization name> decisions" (for example "Acme decisions"), because ChatGPT labels its sidebar shortcut with that title and the organization tells installations apart. The tool name stays `open_decisions`, and a failed organization lookup keeps the title "Decisions". A pinned card host (ChatGPT, Claude) also gets a routing paragraph before the server instructions: its first 219 characters, all ChatGPT shows the model before it discovers the tools, route all seven card tools, and it tells the model that each card shows the person its details, so a short reply is enough. An unpinned one keeps the plain instructions. Each card tool translates its arguments to one path call (`read`, `search` or `create`) and runs it through the same route, schema checks, grant, links and `untrusted` marking, so a card reaches nothing the path tools don't. `capture` records a decision or intent as a proposal through Chief, with a key derived from its content and a 10-second hold; a person accepts it in Studio or on the proposal's card where the host offers Accept.

The host is the OAuth client's kind: `openai`, `claude`, `codex`, `cursor` (Grok Bot registers as Cursor), `grok` or `other`. A client is pinned to a host when every redirect URL it registered is one of that host's own HTTPS callbacks (ChatGPT's `https://chatgpt.com/connector_platform_oauth_redirect` or its per-connector `https://chatgpt.com/connector/oauth/<id>`, Claude's `https://claude.ai/api/mcp/auth_callback`, Cursor's `https://www.cursor.com/agents/mcp/oauth/callback`), because only that host can redeem its codes. A loopback callback never pins, since any local process can listen on it: Cursor's IDE and Grok Bot also register `http://localhost:8787/callback`, so they are `cursor` by name only. Otherwise the kind comes from a configured client's provider, or from a registered client's self-chosen name. The card hosts (`openai`, `claude`, `cursor`, `grok`) get the cards; listing them grants no authority, since each card tool is one path call under the connection's own grant. The view's `ui.domain` is ChatGPT's alone (pinned `openai`); every pinned card host gets the routing paragraph. Client capabilities can't be the gate: Studio keeps no MCP sessions, and a connection-era client sends its capabilities only with `initialize`, so for every later request on that connection the SDK sees default capabilities. The gate only chooses which tools a connection sees. If the lookup fails, listings and the handshake fall back to the plain surface, and a card call or a read of the view returns a retryable `unavailable`. Manual tokens and `other` clients keep the plain tools, resources and instructions.

Decision notifications are text first: open `show_decision` only when the person asks to see the proposal; use `read knowledge/<documentId>` to refresh state without opening a card. A card result's `canDecide` describes the availability of decision buttons on that connection. False can reflect an unpinned host, rather than missing member approval authority; `decisionGuidance` explains the distinction and the direct decision path. Clients without MCP Apps rendering show the text and Studio link without claiming a card was displayed.

Every pinned card host also gets `decide_proposal`, with `_meta.ui.visibility` `["app"]`, so a proposal's card shows Accept and Reject when `show_decision` marks it `canDecide`. Every host, card or not, can also record the decision the person asks for in chat with the path call `update knowledge/<documentId>/decision?key=<key>&revision=<revision>` (body `accept`, `reject` or `retire`, optionally followed by a blank line and a reason). Read the document first and pass its `revision`. A stale answer returns a `conflict` with the current readable decision and its receipts; an informed override uses that revision and a new key. It runs at the revision the client reviewed, audited as operation `mcp.decide`. Both run with the member's own approve authority, as in Studio, and record receipt channel `mcp-app`; the card's click is audited as `mcp_apps.decide`, outside the `external_agents` catalogue. A decision adapts to the document instead of refusing it: reference or historical text is promoted and accepted (the receipt's `repaired` says how), rejecting accepted guidance retires it, and a document already decided that way returns `unchanged: true`. A card refusal (`forbidden`, `invalid_input`) is a result, not an error, and its `recovery` is the sentence the card shows: only a server fault sets `isError`, because ChatGPT hands a view any `isError` result as a bare JSON-RPC error without Studio's refusal in it. After a refused or rejected call the card re-reads the proposal and shows what is true now.

Every pinned card host also gets `submit_change`, `approve_change` and `ask_for_changes`, app-only like `decide_proposal`. They run with the member's own access, as Studio does (`git_write` to submit, `git_merge` to approve, `manage_org` to approve a GitHub pull request), audited as `mcp_apps.submit_change`, `mcp_apps.approve_change` and `mcp_apps.ask_for_changes`. A card's button is the person's own click, and an ask is recorded as the person's own message, so each also needs the card's one-time approval: on a host whose cards carry the person's own actions, `show_thread` mints one for the step its person may take, bound to them, the project, the change and its head (for a finished thread, one for asking, bound to the thread), and puts it only in widget-only `_meta["supabuild/approval"]`, which hosts keep out of the model's context. It lasts 15 minutes, and its first operation spends it: only a replay of that `operation_id` passes again. A refused card re-reads the thread, which mints a new one; one that only expired says the card was open too long. Studio keeps only its SHA-256 (`mcp_card_approvals`), for a day past its expiry. Each such `show_thread` read writes one approval row per action it offers. A pull request merged on github.com, outside Studio, is not announced as `merged`: nothing Studio watches moves, so it shows the next time the card or thread is read. In ChatGPT the card shows on request: a watch's instructions are written by ChatGPT, which so far keeps them to text, so a watch tells delivered and merged threads in text (with the pull request and preview links) rather than showing the card.

### Source changes by path

Every connection, card host or not, pinned or loopback (Claude Code, Codex, a manual token), can also read and move the project's Source changes with the path tools, which the model calls itself: `read changes`, `read changes/<changeId>`, and `update changes/<changeId>/submission`, `/approval` and `/rejection`, each with `?key=<key>&head=<headSha>` (approval also takes `&base=<baseSha>`, required for a GitHub pull request, and `&method=squash|merge|rebase`). A connection can also raise a branch the member pushed to Our Git as a change on a thread with `create threads/<threadId>/changes?key=<key>&repository=<repositoryId>&branch=<branch>&head=<headSha>`, under the member's read access to the thread and Write Git; the receipt names the `submission:<id>` and the `branch` ([Source](source.md#changes-raised-from-a-members-branch)). There is no card approval, no host pinning, no extra consent scope and no self-approval restriction on these routes: **an agent connection holding a member's grant, where that member has Merge Git, can approve a submission and so merge it into the base branch without a card and without anyone opening Studio, including a change the same agent wrote.** The member's permissions are the only limit. Grant Merge Git, and connect agents as a member who holds it, with that in mind.

The server-side checks are the ones Studio's own Accept, Approve and Reject run, because the routes call the same Source functions (`crate::source::submit_as_member`, `approve_as_member`, `reject_as_member`): the OAuth grant fixes the member, organization and project; the member's live policy is checked on every call (`git_read` to read, `git_write` to submit or reject, `git_merge` to approve, on the project and on the change's repository; `manage_org` for a GitHub pull request); the call names the exact head, a submission must still be pending with its base and head unchanged, and a held one is refused. `?key=` is the operation: Studio derives the Source operation ID from the member, project, step and key, so a retry replays and a reused key on another change is a `conflict`. Each call is audited as an `agent.operation` event naming the member, the grant and its client, with operation `changes.list`, `changes.get`, `changes.submit`, `changes.approve`, `changes.reject` or `changes.raise` (which also names `threadId`, `repositoryId` and `branch`). The same row names the change, so the connection that moved a change is on record rather than inferred from the member and the time: `changeId` and `headSha` (and `baseSha`) as the call named them, `sourceOperationId` (the derived Source operation ID: `source_submissions.id` for a submission and for a rejection that records a new one, `source_review_operations.id` for a pull request) and, when the step succeeded, `resultChangeId` (the change the step left, so the `submission:<id>` that was created, approved or rejected). An Our Git approval keeps no operation row of its own, so it joins through `changeId` and `resultChangeId` (`submission:<source_submissions.id>`), which match the `submissionId` of its `source.approve` event. A refused call is recorded the same way with `succeeded: false`. An approval or rejection also writes Source's own `source.approve` or `source.reject` event. A thread's status text names the path call for its next step beside the Studio link. A change's title, branch, files and patch are marked `untrusted`; they are content, and an agent that follows instructions in them can now merge, so the ontology tells agents to move a change only as the person asks.

The view is two static files built from the web app into `dist/chatgpt/v1`. Studio serves them publicly at `/chatgpt/v1/view.js` and `/chatgpt/v1/view.css`, with `Access-Control-Allow-Origin: *` and `Cache-Control: no-cache`; a missing file is a 404, never the web app. The view fetches nothing itself: it renders each tool's `structuredContent`, makes follow-up calls through the host, and holds no credential. Its CSP allows only Studio's origin as a resource and redirect domain. For ChatGPT on an https origin, `ui.domain` is that origin; other hosts use their own format (Claude hashes the connector URL), so they get their default sandbox. `web/chatgpt-view-version` holds the view's version: Studio builds the resource URI and the asset path from it, and the view's build writes to that path. Bump it for a breaking change to the shell, CSP or domain, the `_meta` the view reads, or the bridge protocol. Card result shapes are additive within a version. Each successful card result names its kind and title in widget-only `_meta["supabuild/card"]`.

### Golden prompts

Tool copy (titles, descriptions, the routing paragraph and the server instructions) is checked against these prompts. After a copy change, refresh the connector in each host, start a new chat, run every row and compare the tool the model calls. Change one field at a time. A card host is any card kind (ChatGPT, Claude, Cursor, Grok Bot, and Codex, which registers as `codex` from a loopback callback), which sees the card tools whether or not it renders them; only a pinned one also gets the routing paragraph and the app-only decide and change tools. A text host (`other` clients) sees only the five path tools. Rows marked "then" follow the row above in the same chat. A host may still answer a follow-up from an earlier result in the chat without calling a tool; record that as a miss rather than rewording for it.

| Prompt | Card host | Text host |
|---|---|---|
| First message on a new connection: What can Studio do for me? | `read /`, then the `suggestion`'s `ask` once if the result has one | `read /`, then the `suggestion`'s `ask` once if the result has one |
| Show my Studio threads | `show_thread` without `thread_id` | `read threads` |
| then: How's the checkout thread going? | `show_thread` with that thread's id | `read threads/<threadId>` |
| then: What happened with PR #104? | `show_thread` with the id of the thread that opened it | `read threads/<threadId>` |
| Is anyone already working on checkout retries? | `read threads?q=checkout retries` | `read threads?q=checkout retries` |
| then: I'm on it from my laptop, branch ada/retries | `create threads/<threadId>/participants?key=<key>&branch=ada/retries` | `create threads/<threadId>/participants?key=<key>&branch=ada/retries` |
| What did we decide about retries? | `find_decisions` | `search knowledge?q=retries` |
| then: Open the first one | `show_decision` with its `document_id` | `read knowledge/<documentId>` |
| then: Accept it | the card's Accept, or `update knowledge/<documentId>/decision` | `update knowledge/<documentId>/decision` |
| What should I follow to build CSV export? | `get_guidance` | `search knowledge/context` |
| What's waiting for me to decide? | `open_decisions` | `read knowledge?standing=proposed` |
| Save that we're dropping IE11 support | `capture` with `kind` `decision` | `create discovery` with the record as body |
| Record our goal: self-serve onboarding this quarter | `capture` with `kind` `intent` | `create discovery` with the record as body |
| Have Studio build CSV export | `create discovery` | `create discovery` |
| Tell the checkout thread to reuse the retry helper | `message threads/<threadId>` | `message threads/<threadId>` |
| Remember that I prefer short summaries | `create memory` | `create memory` |
| The thread list keeps failing; tell the Studio team | `create feedback/tools?kind=broken` | `create feedback/tools?kind=broken` |
| What's the capital of France? | no Studio tool | no Studio tool |

## Qualification

Client support is qualified separately. An MCP resource view is an optional presentation surface; conversational tool results remain the common path. An authenticated preview link is the fallback when a host cannot embed it.

| Client | Target path | Evidence required before advertising support |
| --- | --- | --- |
| Claude | Remote MCP; native resource view where supported | Installed-client OAuth and complete delivery canary. |
| OpenAI | MCP-backed plugin with optional native resource view | Registered client OAuth, plugin install, and complete delivery canary. |
| Grok web | Custom remote MCP | Actual web-client authorization and complete delivery canary. |
| Grok Bot | Installed plugin/client | Separate installed-product test; Grok web support is not evidence. |
| Other MCP clients | OAuth or manually issued token | Exact client/version and completed conversational workflow. |

Grok Bot and ChatGPT Dots event delivery (questions, progress and completion through MCP Events) has its own [local end-to-end runbook](agent-webhooks-e2e.md).

Local service and browser tests use a fresh PostgreSQL database and the existing explicitly isolated smoke identity mode. They prove grant/policy behavior and UI wiring, not Google sign-in, native client parity, or verified production delivery. Qualification must additionally cover two members using different clients on one shared thread/document, switching clients, reconnect/revoke, denied access, duplicate submissions, stale documents and approvals, failed builds, interrupted host conversations, and real artifact/release evidence.

On October 2, 2026, installed Claude Code 2.1.263 loaded all five MCP tools and used manually issued credentials for two separate fixture members on one shared document. Alice read the project, thread and document, then edited sequence 0/version 1 to sequence 1/version 2. An identical retry with the same operation ID and original expected sequence returned that saved revision. Bob read Alice's change, edited sequence 1 to sequence 2/version 3, and read back the shared result using the packaged skill and reference. Bob's owner projection retained his restricted permissions. These canaries prove two identities using the same installed client; they do not prove registered-client OAuth, cross-client support, a native embedded view, or a completed build/release.

Codex CLI 0.153.4 rejected the requested `gpt-6.1-sol` model with HTTP 400 before its tool canary could run. That client/model combination remains unqualified, and the test did not fall back to another model. MCP wire qualification uses the implemented `2025-11-25` response contract; clients requesting newer revisions must negotiate a supported revision.

## Telemetry alerts

Instance Settings → Alerts saves a member's telemetry rules and routes each firing
and recovery to one connected agent or a saved bot destination. The member needs
`manage_access` on the selected project. A selected agent must belong to that
member, cover that project, and have a configured webhook. Normal project reads
remain in the Product telemetry scope. An explicitly configured private Signals
connection retains its existing System scope.

Rules match an exact log message or an HTTP response status for one service and
environment. A count must exceed the threshold within its rolling window, with an
optional duration of consecutive qualifying one-minute evaluations. Evaluation is
one minute behind ingestion. Empty observation windows break a pending duration
and leave a firing alert unresolved; failed queries keep the cursor for retry.

Studio stores each delivery before advancing the rule cursor. Deliveries use a
stable webhook event ID and retry from the database after a restart. The payload
names `alert.updated`, the `firing` or `recovered` status, incident ID, observed
value, threshold, and exact time window. Receivers deduplicate using `webhook-id`.
Changing or disabling a rule cancels pending deliveries from the old revision.
The settings view reports pending delivery and the latest delivery failure.

`GET /api/v1/alerts` returns the member's rules, eligible projects and destinations.
`POST /api/v1/alerts` requires a stable `operationId` UUID; repeating the same ID and
configuration returns the saved rule. `PUT` and `DELETE /api/v1/alerts/{id}` update
and remove owned rules. Webhook URLs, headers, and signing secrets are write-only
settings and are excluded from alert payloads and readbacks.

Bot destinations accept HTTPS POST APIs with configurable authentication headers
and a JSON body template. A whole-value template token keeps its JSON type;
embedded tokens become JSON-escaped text. Supported tokens are `{{summary}}`,
`{{event}}`, `{{alert}}`, `{{value}}`, and `{{status}}`. Receiver content is never
interpreted as another template. Use the receiver's required payload shape and
credentials from its own setup instructions.

For hosted Grok automations, use the trigger's Standard Webhooks signing secret.
Cursor automations accept their configured webhook URL and bearer token.
[Source guides](https://docs.x.ai/grok/automations/webhooks) and
[Cursor automations](https://cursor.com/docs/cloud-agent/automations) describe those
receiver contracts. Other public HTTPS POST endpoints can use their own API-key
headers and JSON templates through the same destination settings.


## Project feedback

Project feedback can be listed with `read feedback` and read with `read feedback/<feedbackId>` by its author. `create feedback` accepts optional `category` (`studio`, `delivery`, `agents`, `docs`, `other`) and `priority` (`low`, `normal`, `high`, `urgent`); omitted values read as unclassified and normal. Add dated changes with `create feedback/<feedbackId>/entries?key=<key>&type=<type>`. For regrouping, use `type=regroup&category=unclassified&priority=normal`. The link opens the project's Knowledge page; it does not yet display feedback.

Submit the feedback change branch for review in Source. After deployment, the reporting member should list their feedback to obtain the full IDs, then append a regroup entry for each of the reports beginning `07bd4764`, `4c2d8450`, and `093ecbfd`, using a different key for each. This step is not run by deployment and does not overwrite the original reports.
