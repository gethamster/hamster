# Flows

The recorded runs are the baseline: what the product did on each platform when it was recorded. Each recording's `recorded` says when, against what, and the build where it is known. Our journey is what we want to be true. The team reads the differences between the two to decide what to add and what to remove.

The user journeys `#dev/components` shows, one JSON file per flow, named `<order>-<id>.json`. `bots.json` is the list of platforms each bot is used on (`platforms`: `{ id, label, bot }`, ChatGPT three times, as a normal chat, Work and dots, Claude twice, as Claude and Claude Duet, and xAI's two products once each, Grok Bot and Grok on grok.com) and the capability table, one row per platform under the same name. The page reads every numbered flow file here, so adding or editing a flow needs no code; adding a bot that is not yet listed also needs it in `BOT_NAMES` (`../mcp-apps-index.mjs`) and `BOT_GLYPHS` (`../McpAppsIndex.tsx`).

`overview.json` owns action identities, labels, actors, proof marks, order and exact journey links. `mcp-surface.json` adds associated operations, ordered moves and referenced facts without copying journey screens or labels. Complete authored chat is preferred. Otherwise, only a complete same-step recording with the right people and no setup, departure, blocked or stand-in qualification can supply the exchange. Platform hints affect preference, never eligibility. Native web, wireframe and product-card pieces keep the journey's existing renderer.

`buildJourneyFlow` in `../journey-flow.mjs` derives actions, associated calls, ownership exits and filters, matrix cells and the mapped step-call index from these sources. Labels, conversation text and product cards resolve from their original sources. Proof marks remain hand-maintained.

`overviewStep=<action.id>` opens a panel on the overview. Path and Matrix share the same actions and pane; `view=matrix` selects Matrix and remains in action deep links, modified clicks and copied links. Click, Enter and Space open a pane; Back or Escape closes it. Switching presentation keeps the open action and its panel-owned Back entry. **Open the journey** always appears when the action has a linked journey step.

A person move never contains a call. Main moves and `otherPaths[].moves` record canonical `flowMap.places` IDs, ownership, browser requirements and referenced MCP equivalents. A verified supported departure can become an ownership exit; a verified absence cannot. Surface and ownership must agree. Unknown or unavailable MCP equivalents do not make a supported browser departure disappear, but cannot create hollow call marks. Initial entry and internal chat remain neutral.

Calls use canonical `server:name` keys in chronological order. Calls on linked actions retain real journey ties and pinned source references. Only an unlinked source-guided action may contain a call with no authored journey tie; all its source references must still resolve. Card wrappers name their underlying operation with `runs`, never as a second invocation. `mcp-surface.json.payloadSchemas` stores registered inputs and operation result/refusal variants once, with deduplicated pinned source excerpts. Tool and operation witnesses use separate `tools:` and `operations:` namespaces, each validated independently. Only mapped journey projections and concrete variants needed to define conditional responses are retained. Each call selects its outcome and only proven optional inputs; `journey-flow.mjs` derives the exact method/path and field labels. Sends, Gets back and Refused stay inline with their monospace values; refusals show their real code instead of a successful result. Results show at most six actual fields, then a derived remainder. Conditional outputs use only `fields[].conditional`; unobserved return statuses expose only unconditional fields, without a fixed remainder for conditional fields.
For path-style calls, the name already carries `path`; Sends lists only additional fields and is absent when none remain.

Every panel uses the journey's existing agent frame and screen renderer. A call's `caller` distinguishes the bot from a card in the chat, with evidence in its existing references. Optional `after` coordinates identify a supported source message, card or card action; the resolved anchor is usable only for the selected source. Calls follow that event in order. A card action shows its existing initial state, calls and result. Calls without an anchor follow the conversation inside the same frame, never an inferred first request. No scenario prose, narrator, classification, eval list or cost summary is added.

A linked action without content shows its title and **Open the journey**. Only an action with no linked journey and nothing to render shows “The journey has nothing for this step yet.” The sentence and journey link never appear together.

The two ownership filters, Off platform and On platform, off bot, come from verified main and other-path exits and count distinct actions. Their quiet ExternalLink and AppWindow icons identify canonical places; compound places and aliases resolve to their leaves. Unknown or unavailable MCP equivalents do not remove a verified ownership exit. Path and Matrix share these filters.

Matrix columns show account calls, instance calls, then places grouped by ownership. A filled neutral mark means a call is made here, by the bot or a card in the chat. A hollow mark means the person has an available MCP equivalent but opens our page instead; availability belongs to that person's move, not the action's summary actor. Mixed cells show both marks. The key and grid share the same marks. Cell titles retain main/other-path occurrence and equivalent provenance. Column totals count distinct actions with actual calls, not invocation sums or potential equivalents. Column labels filter matching actions; row labels open the same action pane. There are no row totals or finding-based row tints.

`mcp-surface.json` holds associated operation definitions, pinned source references, groups, move facts and payload schemas. Like `bots.json` and `overview.json`, it is not a numbered journey. Associations do not prove invocation or authorization.

Field names are checked against stored source excerpts; which branch returns them and which optional inputs a call sends are audited by hand.

The step-to-tools index takes `buildToolIndex(catalog, flowFiles, model.byStep)`. Nonempty authored `screens[].chat[].mcp`, including nested `conversation.screens`, takes first precedence. Canonical mapped steps take next precedence, including intentionally empty person/system call sets. Only uncharted steps fall back to `operations[].journeySteps`; charted actions never fall back to broad inventory. Recordings do not create call associations. Known authored calls resolve conservatively to canonical families in first-use order; unknown or ambiguous strings remain visible as unlinked calls, not invented operations or Not built. Whole-journey lists union these effective step calls in actual step order.

Tools is permanently removed as a page and route. Legacy `view=tools` links fall back to the clean Flows overview, discarding tool, group and group-scope route state. Associated operations appear on their action and journey call rows.

`stepCoverage` is keyed by `file#step` and names unsupported operations. Every retained key resolves to a journey step; missing operations are checked at the pinned sources. Browser work does not become Not built. Operation state vocabulary comes from `MapLanguage.mjs`.

Entry follows the homepage’s setup prompt into the person’s bot. Account creation and email verification are manual browser steps in the client’s authorization flow; direct manual registration remains an alternative.

B6 preserves the actual first-project consent flow and separates the person's approval from subsequent bot calls; it is not a plain, closed card.

Getting in follows the fresh hosted GitHub-backed path through source setup and a coding subscription, then separates the optional team rule with a gap. The person names the team and confirms the instance’s address, size and price, adds credit, then the system creates the instance before project creation and bot connection. This fresh organization needs funding for customer compute: an eligible first card can provide starter credit without a cash charge, or a code can provide credit instead. Existing sufficient organization credit avoids a new funding action on a returning path; it does not make funding optional on this fresh path. The credit link opens the concrete eligible-card example, not the code alternative.

GitHub authorization and bot-saved project repositories are separate acts. Source and coding providers are independent connections: B8 keeps its existing repository example, while B10 opens the concrete Claude coding-subscription example. The normal coding sign-in can instead use Codex or Cursor; the example’s Given scopes its provider. GitHub is the fresh hosted path shown here, not a universal requirement for every source configuration or every kind of work.

Ask and decide keeps the question-and-answer path separate from proposing and accepting a decision. After the gap, E7 links Jordan’s proposal, E8 links Marcus’s review and acceptance, and E9 links Priya’s later lookup through her bot in `4-decide.json`. The last card promises finding accepted guidance, not automatic application to later work: that scenario shows retrieval, not a build using the decision. All three remain Not proven yet against their linked scenarios.

The updates action follows coding setup and links to the existing `2-sign-up.json#turn-on-updates-in-this-chat` step; it does not copy that step’s conversation or outcome into the chart.

**Overview proof**

| Cards | Mark | Retained evidence and limit |
| --- | --- | --- |
| B8, GitHub connection | Not proven yet | Earlier [collaboration results](../../../evals/collaboration/results.md), lines 480–482, record local Our Git setup, not fresh hosted GitHub. The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `connect-tesseras-github-repository`, records personal device connection and independent Source readback; the earlier hosted device attempt needed direct OAuth fallback. Its Run 4 note adds two automatic device connections with independently refreshed repository selection. The App was already installed each time; the authored fresh install-then-connect-link sequence remains unexercised. |
| D5, Approve and merge | Not proven yet | [Completed saved-carts delivery](../../../evals/collaboration/results.md#completed-saved-carts-delivery), lines 838–840, explicitly claims no merge, Source approval or release; line 3375 likewise separates Source publication from merge. The Nov 12 hosted request in [`6-ship.json`](6-ship.json), `ask-for-the-frankfurt-label`, stopped before a delivery thread; merge was explicitly excluded. No retained approve-and-merge run was found under `apps/studio/evals/`. |
| B9, Your bot saves the chosen repositories | Proven on hosted | The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `connect-tesseras-github-repository`, records the bot saving the chosen repository at main after fresh personal GitHub connection. Its note retains dated independent Project Source fields and capture names, now corroborated on both Run 4 cold and warm instances after refresh. This proves the unlinked card’s title, not B8’s fresh App installation. Earlier local Our Git setup did not demonstrate this hosted selection. |
| B10, Connect your coding subscription | Not proven yet | Earlier [collaboration results](../../../evals/collaboration/results.md), lines 651–655, record an operator-authorized local Codex import, not personal sign-in. The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `connect-lenas-own-claude-subscription`, records personal Codex sign-in and ready readback. Its Run 4 note adds the bot’s named coding-subscription prerequisite before delivery and normal Codex authorization on both new instances. Neither run exercises the linked Claude-specific Given/When; coding readiness does not identify the Chief model provider. Run 5 connected API providers and changed model preferences, not a Claude coding subscription; its three attempts failed before inference, so connection acceptance does not prove model use. |
| B11, Your instance is created | Not proven yet | Earlier funding stopped at an empty Stripe form; Run 2 created an instance and retained a later connected source-readiness read, but neither explicit human-confirmation replay nor a connected read of `/` before the bot announced Ready. The Run 4 note in [`2-sign-up.json`](2-sign-up.json), `tesseras-instance-is-ready`, now retains the repeated confirmation, same UUID, independent single-instance inventory and later connected project/source read. Cold Ready took 547.798 seconds from confirmation after an automatic second infrastructure execution; warm Ready took 188.771 seconds on its first accepted execution. Neither duration nor retry violates an authored time/attempt bound: none exists. Raw get_instance results are not retained, so neither run shows Ready following get_instance's ready. On 2026-11-13 the step was redefined: ready means the account server's get_instance reports ready true, the product's own definition, and the connected read of `/` is the next step; Run 2's earlier ready-before-read departure stays in that recording's note as history. |
| D8, A pull request is opened | Not proven yet | [`6-ship.json`](6-ship.json) has no pull-request-opening step: `delivered` starts with the pull request already delivered and then opens its thread card. D8 therefore stays unlinked. Its recorded runs stop at the initial request or encounter an existing blocked thread; they do not show a pull request opening. Run 5 likewise produced no PR: three fresh approved continuations failed at model selection before generation. |
| E7, Propose a decision for a teammate | Not proven yet | Earlier Nov 10 test-instance ChatGPT saved a scope; Work and dots began with an accepted hold; Nov 9 hosted Claude used an owner stand-in without a locked decider. The Nov 12 hosted ChatGPT observation in [`4-decide.json`](4-decide.json), `jordan-proposes-the-frankfurt-hold`, now records a separate Jordan member’s one proposal, sole Marcus decider, duplicate check and refused self-acceptance. Its accepted-rule link was absent; the home-page example also differs from Frankfurt. |
| E8, Your teammate reviews and accepts it | Not proven yet | Earlier Nov 9 hosted ChatGPT used an owner stand-in, Work’s cards did not change and test-instance cards timed out or were absent. The Nov 12 hosted ChatGPT observation in [`4-decide.json`](4-decide.json), `marcus-accepts-it-on-the-card`, now records a separate Marcus member pressing the rendered card’s Accept, Accepted guidance and one independent receipt naming Marcus at the reviewed revision. Accept disappeared, so a retried server Accept was not tested; that falsifier remains unproved. |
| E9, A teammate’s bot finds the accepted decision | Not proven yet | Earlier Nov 10 ChatGPT, Work and dots omitted the Frankfurt hold; Nov 9 hosted Grok omitted the card/Marcus acceptance and Claude reported duplicate rules. The Nov 12 hosted ChatGPT observation in [`4-decide.json`](4-decide.json), `anyone-can-find-what-was-decided`, now records Jordan finding the accepted home-page decision and Marcus, then needing a second question for the accepted rule. It does not show Priya’s single-result card, linked documents or cross-project denial. |
| B6, Create your first project, connect your bot | Proven on hosted | The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `sign-in-to-tessera-and-connect-bot`, retains dated independent Projects, consent and Agents read text with capture names in its note. The empty Projects state and creation/connection occurred in Run 1; the retained populated Projects list is later Run 3 corroboration, not an immediate Run 1 reload. This proves the unlinked title through manual custom-MCP setup on an existing instance, not the entire fresh-organization journey or all linked ontology/setup-offer details. Run 7 adds dated Grok instance consent, a new owner grant and authenticated project reads in that step’s Grok note, with an independent server OAuth sequence. The project already existed; this does not reprove first-project creation, nor retain the linked full read of `/`, ontology, updates offer and setup note. |
| C6, Teammate connects their bot | Proven on hosted | The Nov 12 hosted ChatGPT observation in [`3-teammate.json`](3-teammate.json), `marcus-connects-bot`, retains the exact dated authenticated session user and self-owned connection/project fields, with the capture name, in its note. Matching those independent fields to the first tool read checks the linked Then’s person/project and both wrong-person/wrong-project falsifiers. The local recovery account and project grant were not the account-site invitation path; first-tool identity/Approve introspection was unavailable, and Approve is corroborated separately by the grant and recorded member card acceptance. |
| B7, Save and accept a team rule | Proven locally | The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `save-tesseras-first-rule`, records the owner’s accepted screenshot rule, owner/mcp-app receipt and an exact repeat leaving one document and receipt. It differs from the linked rollback rule, and no authoritative Chief/Discovery invocation count was obtainable. The qualified observation does not raise the existing local mark. |
| B12, Turn on updates in this chat | Not proven yet | The Nov 12 hosted ChatGPT observation in [`2-sign-up.json`](2-sign-up.json), `turn-on-updates-in-this-chat`, records native chat subscription setup and readback, not a webhook receiver or successful Studio test event. Subscription configuration does not prove notification delivery. |
| C7, Their bot answers with the team’s rules | Proven locally | The Nov 12 hosted ChatGPT observation in [`3-teammate.json`](3-teammate.json), `marcuss-bot-already-knows-the-rules`, records accepted screenshot-rule text and a link for the actual member. No guidance card rendered, the rule/question differed from rollback/Frankfurt and authoritative no-Discovery evidence was unavailable. |
| D1, Ask your bot for a change | Proven locally | The Nov 12 hosted ChatGPT observation in [`6-ship.json`](6-ship.json), `ask-for-the-frankfurt-label`, retains the earlier workspace/recovery and generic model-start failure with its separate HTTP500 constraint evidence. Its Run 4 note distinguishes stored-failure replay/operation-ID conflict, cold automatic workspace replacement and fresh warm/owner requests shaped, saved and typed-approved without human restart. The latter reached a real HTTP409 model boundary and the bot relayed “The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.” The new request’s Chief UI still showed a generic model error. No working delivery thread, build, preview, pull request, merge or deployment followed; owner/Codex/home-page scope and typed approval do not prove Priya/Claude/Frankfurt or D5’s reviewed-head merge. Run 5 on oss-system 5dbd7e2e adds the personal-key route: accepted API-provider connections, three distinct fresh approved asks and the same “Studio model.selection 503 Service Unavailable: This installation's hosted model transport does not support the selected provider yet.” across personal Claude and personal/instance OpenAI configurations. Independent traces stopped before generation; all three Chief views remained generic. Upstream key validity and the exact configuration guard remain unproven; no build or PR followed. |
| D9, Your coding agent joins the idea's thread | Proven locally | [`19-local-dev.json`](19-local-dev.json), `find-and-join-the-ideas-thread` and `check-for-overlapping-work`: on 2026-11-20 a local cargo dev stack at oss-system 24f6e970, driven by the live-eval MCP harness, found a seeded thread with `threads?q=` and the teammate joined it; the thread page showed her local session. The thread was seeded with `studio threads create`, not opened by Chief. No real coding agent took part. |
| D15, Chief opens a thread without delivery | Proven locally | `ask-chief-for-a-thread-without-delivery`: on oss-system 322e50fd Chief's create_thread with startDelivery false opened one thread record with no scope or delivery sandbox, gave its link, and the session joined it. A 2026-11-21 rerun on the merged revision 631915f3 was blocked by the local environment (Chief's workspace sandbox could not restart after a container-engine hang), not by the product; the merge did not change the code it uses. |
| D10, Your coding agent saves lessons and choices | Proven locally | [`19-local-dev.json`](19-local-dev.json), `save-a-lesson-as-you-go`: a lesson note and a decision whose path link and path supersedes resolved; accepting it made the replaced decision historical. One founder account published and accepted. |
| D11, Your pushed branch is raised as a change | Proven locally | `raise-the-pushed-branch-as-a-change`: raise, refusals, re-freeze, reject and merge on oss-system 322e50fd; when main moved the change went held in the listing with "Merge the base branch into <branch>, push, and raise it again." and Studio never wrote to the branch. Branches were pushed with the slot's Source token. |
| D12, Close out: your claim is released | Proven locally | `refresh-the-claim-in-place` and `close-out-and-release-the-claim`, the fallback for an instance without joins: the teammate, without approve permission, replaced her claim in place and retired it. |
| D13, Threads start only from Chief | Proven locally | `threads-start-only-from-chief`: MCP `create threads` refused with recovery through Chief, POST `/api/v1/threads` answered 405, no New thread control, and Chief started a thread that delivered a change, on oss-system 0abf3b51 with a Vertex model and an imported Codex sign-in. |
| D14, The thread shows what it produced | Proven locally | `the-thread-shows-what-it-produced`: Studio's thread page listed raised and delivered changes, the delivery sandbox row, Nothing produced yet, and local sessions under Who is involved. |
| D16, The thread tells its story | Proven locally | `the-thread-tells-its-story`: on oss-system ff0dd64a a local cargo dev stack's media thread showed no bubble restating the title, a decision proposed, accepted and then quietly added to the thread in that order by its own history, and its change under Changes above Artifacts, light, dark and phone; main's web on the same data is the before (title bubble, accepted above proposed, the change inside Artifacts). An earlier run on 18187c0d covered a real delivery with several changes. |
| D17, Your coding agent shares a screenshot on the thread | Proven locally | [`21-media.json`](21-media.json), `share-a-screenshot-on-the-thread`: on 2026-11-23 a local cargo dev stack at oss-system fd09cef5, driven by the live-eval MCP harness, created an item on a seeded thread, uploaded a 27,454-byte PNG with `curl --upload-file` to its link, got the same item with a fresh link on a retry, and had the used and retried links refused with "This item is already uploaded."; Studio then served the file byte for byte and a JPEG preview. The founder stood in for Priya and no real coding agent took part. |
| D18, The screenshot goes on your change as evidence | Proven locally | `evidence-goes-on-the-change`: on the same stack the item was attached to a branch raised as a change on the thread, with the raised head recorded and the thread attachment kept, then detached from the change and the thread, which deleted it. The repository's enrollment was marked active in the slot database, because its credential store needs sandboxes. |
| D19, A teammate's bot opens it by link | Proven locally | [`21-media.json`](21-media.json), `a-teammates-bot-opens-the-screenshot-by-link`: on 2026-11-23 a local cargo dev stack at oss-system 48052b41 issued a link to the teammate's OAuth connection, and curl with no session got the screenshot byte for byte with its type, inline, sandbox, nosniff, no-referrer and private caching for the link's remaining life; each fetch was logged under the teammate and that connection. The link was issued by a scratch caller of Studio's internal function, because thread and change reads give links only from build step 6, so no bot read it from a thread. |
| D20, The link ends with access | Proven locally | `a-link-stops-when-access-ends`: on the same stack the link answered 404 at once after the founder removed the teammate's role over MCP (and 200 again when it was restored), after the teammate revoked the connection in Settings → Agents, after the item's last attachment was removed, and one second after a 60-second link expired; the same signature on another item, rendition or expiry answered 404. The item was removed by a scratch caller, because its MCP removal route is build step 2's. |
| D21, Your delivery's walkthrough screenshots are media | Proven locally | [`21-media.json`](21-media.json), `a-delivery-walkthrough-is-media`: on 2026-11-23 a local cargo dev stack with delivery sandboxes at oss-system 131dc681 ran real Codex deliveries on a small test repository. Each `team.delivery_screenshot` stored a media item on the thread with its generation, index, side and pair; a steered second round in the same generation replaced all three items, and the replaced ones were deleted at once; the thread page showed the retaken pair from media and the thread read kept its shape. Submitting a thread's change attached its walkthrough to the change with its head; the attach-as-it-arrives path ran against an open change seeded in the database. The pull request walkthrough (GitHub) was not exercised live; a database test reads its images from media. |
| D22, Older walkthroughs move into media | Proven locally | `older-walkthroughs-move-into-media`: on the same stack, four pre-media walkthrough records (seeded by script in the old shape, since the stack never ran an older Studio) moved on the media loop's next pass: the three current items became media under their old ids and times, the replaced take stayed a record, and the thread read was byte for byte the same before and after. |
| D23, Your teammates see the screenshots on the thread | Proven locally | `media-shows-on-the-timeline`: on 2026-11-23 a local cargo dev stack at oss-system d49afcfa took MCP uploads two minutes apart (one screenshot, two screenshots, a Before / After pair, an MP4 with a poster and a WebM without one); the thread page showed them as a single card, a grouped card, a side-by-side pair and a video card whose WebM played in place from a play tile, an image opened full size, and light, dark and 390 px widths fit. A teammate who cannot read the thread got 404 for every item. |
| D24, Add a photo or clip with the composer | Proven locally | `share-images-from-the-composer`: on the same stack a PNG and an MP4 added with the composer's + became the thread's media, the message carried their ids and they showed under it and nowhere else; PDFs and oversized video were refused as media. Chief takes no turn on a stack without sandboxes, so the agent's preview part is shown by a Postgres and RustFS test, not a live turn. |
| D25, Reviewers see evidence on the change | Proven locally | [`21-media.json`](21-media.json), `add-evidence-on-the-change-review`: on 2026-11-23 a local cargo dev stack at oss-system a8ace869 showed the agent's screenshot in the change review's Evidence section above the files; the founder, signed in to Studio in a real browser, added a before and an after with Add evidence and they sat side by side; raising the branch again at a new head kept the change and labelled the earlier items "taken at 1238fe9", and an item added at the new head had no label. The teammate, who cannot read the change, got 404 for its media, files and adding, and not_found over MCP. The repository's enrollment was marked active in the slot database. |
| D26, Evidence goes on the release build | Proven locally | `evidence-on-a-release-build`: on the same stack, with Studio pointed at a local Releases host holding one seeded build, the founder added a screenshot to the build with Add evidence and the agent attached its screenshot to the build over MCP; the teammate, without organization management, had no Builds tab and got 404 and not_found. The build was a seeded record, not a real build, and cargo dev passed the Releases settings to Studio through a local, uncommitted change. |
| D27, Chief answers from the screenshots on its disk | Proven locally | `chief-answers-from-the-media-on-disk`: on 2026-11-23 a local cargo dev stack with sandboxes at oss-system 55745146 had a thread Chief opened, a change raised from a pushed Our Git branch and a screenshot on each; asked by the teammate, Chief synced `/workspace/media`, viewed both previews from disk and described the highlighted Annual plan ($96/yr, "Save 20%") and the declined checkout, which the captions did not say. |
| D28, Media leaves Chief's disk when access ends | Proven locally | `media-leaves-the-disk-when-access-ends`: on the same stack, after the thread stopped inheriting project access, the next sync in the teammate's conversation removed the thread's screenshot, its listing and its index row, and kept the change's screenshot under the change only. The restriction was sent as the Access page's request for the thread from the founder's browser, because Studio has no thread access page. |
| D29, Your bot reads the media with its own links | Proven locally | `a-bot-reads-the-thread-with-its-media`: on 2026-11-23 a local cargo dev stack at oss-system f30878a5 listed the thread's 12 items in `read threads/<id>` and the change's 3 in `read changes/<id>` (with the head each was taken at), each with a url and previewUrl issued to the reading connection that answered 200 with no session (originals byte for byte); six previews followed their captions as image blocks under 150,000 characters. A teammate whose connection covered only her own project was told the thread's project and how to add it, not “Check the ID”; connected for it, she got links of her own. No real Grok, claude.ai or Claude Desktop reached the localhost stack. |
| D30, The card shows the media and plays video | Proven locally | `the-card-shows-media-and-plays-video`: on the same stack the real thread card (view v2) in the repository's reference MCP Apps host, under the spec CSP from a Claude-pinned connection, showed the media inline and fullscreen in light, dark and phone width, the pair side by side, the change's Evidence, and played each video from its member link with no CSP violation. claude.ai's and ChatGPT's own sandboxes were not exercised. |
| D31, A Slack answer names the thread's media | Proven locally | [`21-media.json`](21-media.json), `a-slack-answer-names-the-media`: on 2026-11-23 a local cargo dev stack at oss-system 494a5433 (no sandboxes) took signed Slack events at its real ingress route, offered and confirmed the one-time link and started the ask as the founder; Slack's Web API was a local recorder. Chief cannot start without sandboxes, so a scratch caller ran the worker's own posting code with a completed answer naming the thread. The channel post carried four captions with sign-in links (401 signed out, the image signed in), the thread's link, `unfurl_links` and `unfurl_media` false, and no file call or bytes. |
| D32, A Slack DM adds your own link | Proven locally | `a-private-slack-message-adds-her-own-link`: on the same stack the DM post added a member-scoped link per item, issued to the founder's Slack connection; each opened the image with no session (curl and a cookie-less browser at phone width) and the channel post had none. |
| B3, Approve your bot | Proven on hosted | Historical proof remains unchanged. The dated Run 6 note in [`2-sign-up.json`](2-sign-up.json), `approve-bot`, records grok.com custom account-connector Connected without observed consent, then one independently logged HTTP401 `access_missing` and no way to authorize. Its discovery/registration/token history is unknown, not proved absent; the older Cursor-client capture is retained separately in `bots.json`. Run 7 proves bounded instance consent, not Grok account sign-up. |

An already connected repository does not prove a fresh connection, and publishing a Source change does not prove its merge.

Journeys are written as Given/When/Then scenarios with a falsifier. They are not Gherkin files: nothing parses or runs them, and there is no serializer. A flow's `title` names it and its `story` says in one line who does what; then come its scenarios. A scenario is `{ given, when, then, falsifier }`: the starting state, the one action, the observable outcome, and what would prove it false. The scenario text stays in the flow JSON beside its screens, so a step's words, screens and recordings cannot drift apart.

A flow is two layers that never share text: `{ id, title, story, done, steps, observed? }`.

## Map vocabulary

Import `JOURNEY_PARTS`, `JourneyTag`, `ProofScale`, `MapLegend`, `MAP_STATE_NAMES` and `OPERATION_KINDS` from `../MapLanguage.mjs`; consumers import `../map-language.css` explicitly.

| Rule | Map language |
| --- | --- |
| Journey part | Colour only Getting in, Bringing the team in, Request to merged change, Ask and decide, and Operating the instance, mapped in that order to `--chart-1` through `--chart-5` via `--map-part-1` through `--map-part-5`. Use the canonical names and `JourneyTag`. |
| Actor | Print You, Your bot, The system, A teammate or A teammate's bot as muted words, not coloured badges. |
| Proof | Use the neutral two-cell `ProofScale`: 0 = Not proven yet, 1 = Proven locally, 2 = Proven on hosted. |
| Optional | Use `optional: true` for skippable actions; print `MAP_STATE_NAMES.optional` in the actor position and retain the actor in accessible text or a tooltip. |
| Not built | Reserve dashed outlines for Not built; keep the deployment box. |
| Kind, availability and coverage | Print operation kind and availability as words: Read, Write, Destructive, Hand-off to a person; Not live yet and Local or self-hosted only. Keep coverage in detail or filters only. |
| Annotation limit | At most two discrete annotations per item on charts: actor or Optional plus proof. Journey tint groups items without another badge. |
| Legend | Use one `MapLegend` with only present entries, always in fixed registry order: journey parts, proof scale, then Not built. Do not add legends for actor, kind or availability words already printed on items. |

Assign a map item's journey part explicitly; a documentary reference or step link identifies its source, not its part. Proof remains hand-maintained, not a report of test results.

## Our journey: `title`, `story`, `done` and `steps`

These say what we want to be true, never what a run did: no vendor's address, model label, observed timing or one platform's wording. Our own limits ("within 60 seconds") are ours. Where our words name the person's bot they write `{bot}`: the page reads it as the step's cast bot when no platform is selected. A flow's `title` or `story` that names two people's bots writes `{bot:<platform id>}` for each. With a platform selected, every `{bot}` and `{bot:<platform id>}` reads as that platform's bot: the view is the whole journey on one platform.

- `story` is one line: who does what, and where.
- `done` is the scenario the whole flow must make true, named "The whole journey". The canvas shows it to the left of the flow's steps.

A step is `{ id, title, who, cast?, screens, given, when, then, falsifier, friction?, evals? }`:

- `id` names the step in its flow, for recordings to point at.
- `label` is the step's short name, three words at most, for where its title is too long to read.
- `cast` is the platform `id` our journey casts the step on. Leave `cast` out when the step is the same whatever bot the person uses. `cast` is the default example and also marks a bot step; the intent holds for every platform in `bots.json`. `{bot}` and `cast` stand in for a Scenario Outline because the placeholder is also filled inside `screens`.
- `who` names the person taking the step; their chat turns carry it as their accessible name.
- `screens` holds what the step must show, from the code, in order, as one or two frames. A screen is one of:
  - `{ "card": "surface/state", "data": { "dotted.path": value } }`, a real MCP card from `SURFACES` in `../mcp-apps-index.mjs`, with `data` put over its fixture;
  - `{ "web": "key", "data": {...} }`, a real Studio component from `WEB_SCREENS` in `../McpAppsIndexWeb.tsx`;
  - `{ "wireframe": { "page", "by", "source"?, "title", "pill"?, "elements": [], "actions": [] } }`, a page drawn from our own code, `by` "Dashboard" or "Website" with `source` the `oss-dashboard/` or `oss-website/` file; a Studio page is a `web` screen;
  - `{ "missing": "The one sentence that must be true." }`.

  Our journey never shows a conversation or another vendor's page: those are only ever recordings. It shows a real screen only where the code has one; elsewhere a `missing` sentence says what must be true. So the experience itself is in the recordings: read a platform's ground truth to see it.
- `given`, `when`, `then` and `falsifier` are the step's one scenario, one line each.
- `friction` is one sentence naming a real gap between our journey and what was recorded that holds whatever bot is used, and its fix. Leave it out otherwise. It is our note on the journey, shown under the scenario and never part of the scenario itself. It names no platform: a gap one platform shows is the `fix` on that platform's recording. The frictions still waiting for that sorting are listed in `npm test`, and the list only shrinks.

## What was recorded: `observed`

`observed` holds only what was recorded, keyed by platform `id`. A recording is a result of one of our steps, or of a platform's own step, not a scenario of ours. The page lays a platform's recordings in our steps' order; the order in `observed` places a platform's own steps. `browser` is the one key that is no platform: the runs recorded in a browser or in Studio, which are the same whatever bot the person uses. An entry is `{ step, title, who, given, when, then, screens, model?, ranBy, blocked?, note?, departs, setup?, fix?, verdict?, recorded }`:

- `step` is the `id` of the step of ours it attempts, or `null` for a platform's own step that isn't ours, which follows the recorded step before it. A bot step is recorded under a platform, a browser or Studio step under `browser`. A step has one recording per place. A second run goes in `note`, with where it ran; only the recording itself carries `recorded`. A `browser` entry names no bot unless the recording depends on one, and then its `given` says which bot's run it came from.
- Judged recordings (`verdict` or `fix`) are retained, not replaced. Add a newer run for the same step and place to `note`, with its date, build, short result and capture-location words. A new judgment requires an explicitly dated update.
- `title`, `given`, `when` and `then` are what happened there, in that platform's own terms, each a non-empty line; `then` is never our step's own Then. `when` is one action: the first message sent; follow-ups and their replies go in `then`, in order. A `given` may state the instance's state before the action, even when another platform's recording is the evidence, phrased as state; it never tells another bot's actions as part of this platform's step. A bot saying it did something is not proof that it did: `then` states what was observed (a card, a task row) and gives the bot's statement as a statement.
- `screens` are the screens as captured, by the same kinds as above plus `{ "chat": [{ "from": "person" | "bot", "text": "..." }] }`, a bot's turns word for word, and any vendor's page as a wireframe with its `by`. A link's address reads `<link>`; its words are as recorded.
- `model` is the model label the platform showed, when the capture shows one; `ranBy` who ran it, the persona's own test account or the instance owner standing in; `blocked` what stopped the run when it stopped short; `note` one clause on what else sets the run apart.
- `departs` says how a recording of one of our steps compares with it: one sentence on how it came out other than ours, or `null` for came out as ours. Every such recording has it, so a recording that says nothing is never read as agreement. A platform's own step has none.
- `setup` is one sentence on what in the run's starting state did not match our step's Given, so the run could not show the step: the account was already signed in, the repository was connected beforehand, a record was seeded, the owner stood in so the receipt names him, or the run order made the step impossible. Like `departs`, it is a fact about the run and needs evidence: it is written only where a recording or the run's setup shows it. Absent means the starting state matched, or nothing shows otherwise. It is only on a recording of one of our steps. Such a run asks for a rerun, not a product decision; a recording with a `setup` that came out as ours (`departs: null`) is still ours.
- `fix` is one sentence: the change this platform's difference asks for, when it is that platform's alone. It is only on a recording with a `departs` sentence, `blocked` or `setup`.
- `verdict` is a person's judgment of that difference: `{ "is": "product" | "ours" | "setup", "at": "YYYY-MM-DD" }`. `product`: the product must change. `ours`: our step must change. `setup`: not a real difference, it came from how the run was set up. `at` is the date it was judged. It is added only when a person on the team has said it, and only where `departs` is a sentence or `blocked` is set; a `product` verdict needs a fix, the step's `friction` or the recording's `fix`. Absent means not judged; there is no `null` form. Where a recording has one, it is what the team reads, over its `setup`. `npm test` checks verdict shape and dates, including that a verdict is not older than its recording.
- `recorded` is when and against what: `{ at, on, build? }`, the date the capture ends, `hosted` or `test instance`, and `build` the commit the instance was checked out at (`oss-system <sha>`) only when the recordings state it.

Names follow one rule: the instance owner's own identifiers never appear in these files. Wherever they were recorded, hosted or on a test instance, they read as the cast's, so each thing has one name and a test can check the rule. His name reads as Lena, the cast's instance owner (where "Lena" in a recording is his own account, its `note` says so); an email address of his that a persona's account used, as that persona's tessera.dev address; his workspace as Tessera, his organization as Lena's Org, his tenant as tessera.tryhamster.dev, a sign-in named for his workspace as hamster-tessera, his repository as tesseralabs/tessera-app (tessera-app); his GitHub login, wherever it stands (a repository's owner, a pull request's author), as tesseralabs, the cast's one GitHub identity, since every persona's account is linked to the same one; and his Studio GitHub App as system-tessera-tryhamster. This holds in recorded chat text, cards, Studio screens, pages and notes alike. That repository is a small test repository with only a home page: where a recording's meaning depends on that, its `given` says so, "a small test repository standing in for Tessera's app", so the cast's name does not make a setup difference read as a product one. Where the owner stood in, the entry's `ranBy` says so. Test accounts and their tags (`oss-marcus`, `[oss-jordan]`), bracket tags in record titles and test-instance names stay as recorded. `npm test` holds every flow file to the cast's names: the repository's owner, tenant hosts, email domains, GitHub logins and GitHub Apps.

## The page

The platform switch shows our journey, or one platform's ground truth. Our journey shows our steps with their screens from the code, each marked "Our journey". A platform shows only what was recorded there: each recording in its own words, marked "Recorded on <platform>, <date> on <hosted Studio or a test instance>", its origin mark naming who ran it and the build; each of our steps never recorded there as a gap with nothing of ours; and the platform's own steps. A browser or Studio recording shows on every platform, marked as recorded in a browser or Studio, not on that platform. The flow's story gives way to "Seen on <platform>: n of m bot steps", counting our bot steps only. Changing platform keeps the same step of ours in view.

With a platform selected, the layer switch lays our journey over its ground truth ("With our journey") or takes it off ("Ground truth", the default). Laid over, each place where the two differ is a splice, named for the decision it asks of the team:

- "Expected, not observed": a step of ours never recorded there, to add or to make true. Laid over, our journey adds its words, the step's title and scenario. Its screens show only in Our journey, so nothing in a platform's lane looks recorded when it was not.
- "Not in our journey": a step the platform took that isn't ours, to remove or to adopt.
- "Not a fair run": a recording of our step whose run started from a state other than our Given (its `setup`), so it could not show the step: to run again, not to decide on.
- "Differs from ours": a recording of our step that departs from it, stopped short, or does not say how it compares, with how, and our step beside it.

A browser or Studio step is never a splice. Friction, our note on the gap, shows in our journey and with our journey laid over, never in a platform's ground truth.

The known gaps today: `ship` and `deliver` have no unblocked recording past their first step, so for seeing a change and shipping it the page shows our journey alone; and many `sign-up` recordings differ because of the starting state, not the product.

`npm test` checks every file. After `npm run build`, `npm run test:dev-components` renders every step and every platform's ground truth in Chrome, first on the dev server and then on the production preview. Set `STUDIO_DEV_COMPONENTS_PREVIEW_OUT_DIR` to an absolute output directory from `vite build --outDir` to check an isolated production build; build its card assets with `vite build --config vite.mcp-apps.config.ts --outDir <output>/chatgpt/<version>` so both builds share that output directory.

Fit stays active while cards or the viewport resize, until manual pan, manual zoom or a new artboard selection. For cold verification, set `STUDIO_DEV_COMPONENTS_CACHE_DIR` to a fresh temporary directory for each run; this isolates the dev cache from running previews. The isolated output directory also supplies the dev server's card assets.

## Illustrated collaboration journeys

Flows 7–12 demonstrate the collaboration contracts using the existing client frames.
Their conversations are authored illustrations, not captured host transcripts.
Each step names its `evals` (for example `["COL-17"]`); the page reads the current
status and recorded evidence from the same ledger as the Evals section. Follow
that link for the full contract, or follow a contract back to its demonstration.
Do not add `observed` to an illustration: it requires actual host recordings.
For these illustrations, the platform switch shows the same conversation in the
selected client frame, retaining the illustration label, and offers no layers.
For other journeys, it shows each platform's recordings or its gaps.
A demonstrated interaction is not a claim that every branch of its linked eval
is pictured; the contract and evidence describe the complete verification.

Each collaboration eval now maps to a sequence of steps, including named paired
cases where the original verification used independent fixtures or arrival orders.
The Evals canvas renders those steps directly with their Given/When/Then and
falsifiers. The same steps remain editable in these journey files; there is no
second copy of the interactions for Evals.

`../collaboration-evidence.json` maps every COL ID to exact section headings in
the owning results ledger. The parser loads the original section text, including
request identities, Source revisions, validation and historical limitations.
The current checklist verdict is shown first; expandable verification records
preserve older failures and partial checkpoints without treating them as current
status. Add a heading mapping and linked journey steps when adding an eval.

### Continuing conversations and handoffs

A screen can also be `{ "conversation": { "who", "bot", "screens" } }`.
Its inner screens are ordered chat blocks and incoming notifications. The person
and client are always visible in the frame header; two conversation screens show
the two perspectives side by side. Retain the earlier exchanges that make the
next reply understandable. Do not copy an owner's private history into a teammate
panel. Named paired cases remain separate verification branches.

An incoming notification is `{ "notification": { "event", "summary", "from",
"to", "outcome", "references": [{ "label", "value" }] } }`. It appears between
chat turns at the point it arrives, rather than masquerading as an assistant's
reply to a new user prompt. Its expandable webhook details expose the event type,
outcome and contextual references. These are illustrations of the linked verified
callbacks, not an active subscription or a captured host UI.

Both screen types use the existing client frames and conversation bubbles. The
client selector changes the presentation while keeping each person's identity,
conversation and evidence intact. Notifications are inspectable on the canvas
and in the step-through view; ordinary live card previews remain inert.

Flows 14–17 illustrate the `LEARN-nn` contracts through connected clients.
On an illustrated assistant turn, `mcp` lists the example calls in order as
`verb path` strings. Those calls feed the shared step-level **Tool calls** list,
not a per-turn disclosure. Use placeholders for IDs, reviewed revisions and
request keys. Keep private dreaming evidence in the scenario setup and show the
subsequent client read.
Studio Knowledge screens use the actual components with fixture records.

Flow 18 (`18-team.json`) contains one authored conversation each for `TEAM-01`
and `TEAM-02`, defined in `../../../docs/team-eval-contracts.md` with their ledger
in `../../../evals/team/results.md`. Both are **NOT RUN**, without an `observed`
layer or live execution evidence. The member tools are source-supported at
`oss-dashboard@5bf62160ed33b7f4e4325c89e6c9c8bd58c5ea14` and registered on hosted
build `70c48f53`; their availability does not change the evals’ **NOT RUN** status.

Flow 19 (`19-local-dev.json`) is the local-dev workflow: a developer's own coding
agent connects, checks for overlapping work, claims the idea, saves lessons and
choices and raises the pushed branch as a change on the thread, and threads start only
from Chief; claim notes are its fallback. Its steps name no `cast`: they hold whatever coding agent the
developer uses, and `bots.json` has no coding-agent platform. Its recordings are
therefore under `browser`, from a local cargo dev stack (`test instance`) driven by
the live-eval MCP harness, with each MCP exchange drawn as that harness's wireframe and
Studio pages as `web` screens; `thread-artifacts` renders the thread page's Artifacts
and Who is involved. Chief opens a thread without delivery when the ask says the idea is built elsewhere.

Flow 21 (`21-media.json`) is media on threads and changes (decision 622a0587): a coding
agent uploads a screenshot of the working copy to the idea's thread through a one-time
upload link, a chat-only bot sends one small image inline, the same item goes on the
raised change as evidence, bad uploads and members without access are refused, the thread
page shows the items as timeline cards (grouped, paired, video in place), and a teammate adds
a photo and a clip with the composer's +. Like
flow 19 its steps name no `cast`, and its recordings are under `browser`, from a local
cargo dev stack driven by the live-eval MCP harness and `curl`. Build step 3 adds the
member-scoped link: a teammate's bot fetches a screenshot with no Studio session through a link
issued to them and their connection, and the link becomes a bare 404 once their access, the connection
or the item ends or it expires. Build step 4 adds a delivery sandbox's walkthrough as media
(`a-delivery-walkthrough-is-media`, from real deliveries on a stack with sandboxes) and the move of
walkthroughs from before media (`older-walkthroughs-move-into-media`). Build step 6 adds media in MCP
reads with links issued to the reader (`a-bot-reads-the-thread-with-its-media`) and on the thread card
(`the-card-shows-media-and-plays-video`). The change review's and a Releases build's Evidence sections
(build step 7) are `web` screens, `change-evidence` and `build-evidence`, with stand-in stills drawn
from each caption. Build step 9 adds Slack: an answer that names a thread lists its media as
captions with Studio links that need sign-in, and a direct message adds the linked member's own
link. Build step 11 adds media on disk: Chief syncs the media of every thread and change the
member can read into `/workspace/media` (index, item files and metadata, per-target
listings), looks at a screenshot before describing it, and loses the files of a thread
once the member loses access to it. Every step's recorded run also notes the combined run of
all steps on one cargo dev stack with sandboxes (maxtuzz/media at e8267534). Each media build step
adds its own steps here.
