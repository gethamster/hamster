---
name: system-mcp-routes
description: >-
  Use when adding or changing what agents can do through the System MCP
  (Supabuild's read, search, create, update and message tools): a new
  capability, path, verb, query, tool, card tool or tool description. Add a
  route on a noun path under the five verbs; do not add a tool.
metadata:
  audience: "contributors"
---

# System MCP routes

The System MCP's design is five path tools: `read`, `search`, `create`, `update` and
`message`. Each takes a resource `path` and, where the path says so, a Markdown `body`.
Agents call `read /` first; the ontology it returns lists every path. A route turns
verb + path into one Studio operation under the caller's grant, checked against that
operation's own schema. A new feature adds paths, never tools.
Code: `apps/studio/server/src/system_mcp/` (`tools.rs`, `tools/route.rs`, `ontology.md`).

## Add a capability

1. Name the thing as a noun path: `members`, `incidents/<incidentId>`, `signals/traces`.
2. Pick the verb by its effect:
   - `read`: return one thing or a listing. Filters, including a `q` among other filters,
     are query names on the listing.
   - `search`: find by words or by a request across a collection (`knowledge?q=`,
     `knowledge/context` with a body).
   - `create`: add a new record, also under an existing thing (`invitations`,
     `threads/<id>/deliveries/retries`, `signals/suggestions/<id>/thread`).
   - `update`: move an existing thing to its next state. Name the step as a noun under
     it: `changes/<id>/approval`, `incidents/<id>/closure`, `knowledge/<id>/decision`.
     Never put a verb in a path (`/approve`, `/close`).
   - Ending or removing a thing is also `update` to its end state
     (`threads/<id>/cancellation`, `memory/<id>/removal`, `invitations/<id>/revocation`).
     There is no `delete`: it is unlisted, and its old calls are refused with their
     replacement through `MOVED`.
   - `message`: send words to an agent conversation or a teammate.
3. Add the `Route` to `ROUTES` in `tools/route.rs`. A change that cannot replay by its
   content takes `key` (`?key=<key>`); a change without one must have no further effect
   when the same call repeats.
4. Add the row to its section in `ontology.md`.
   `the_ontology_and_the_routes_match_both_ways` fails until the route and the row agree.
   A new entity gets its own `## <name>` section, starting with one sentence that says
   what it is: `read /` shows only that sentence in its index, and agents read the
   section with `read ontology/<name>`. Put rules for one entity in its section, not in
   `## Rules`: `read /` returns Rules in full, and
   `read_root_is_a_short_index_and_sections_read_in_full` caps it at 16,000 characters.
5. If agents choose the verb by its tool description, name the new path in that verb's
   `description` in `tools.rs`.
6. If agents will likely guess another verb for the path, add that guess to `MOVED`. The
   refusal then names the right call.

## Do not add a tool

- A capability is a route, never a tool: no `do_x`, `get_x`, `show_x` or `x_action` tool,
  and no new `Verb`. A tool name is a public contract, and each extra tool costs every
  client context and routing accuracy.
- Beside the five, card hosts list the eight MCP Apps card tools
  (`open_decisions`, `find_decisions`, `show_decision`, `capture`, `show_thread`,
  `get_guidance`, `show_message`, `show_source`; `find_decisions`, `show_message` and
  `capture` draw no card and the model answers in words), and the app-only person actions (`decide_proposal`,
  `ChangeAction`). Each card tool already translates to one path call
  (`Card::request` in `mcp_apps.rs`). They stay tools because MCP Apps and the OpenAI
  Apps SDK bind a card to a whole tool, with no per-result opt-out: on `read`, every read
  would open a card. Keep their listed definitions small (no output schema).
  `submit_feedback` (now `create feedback/hamster` with `about=tool`) and `delete` (now `update` to an end
  state) are unlisted and kept only so old clients get served or redirected. Removing or
  adding any tool changes the public contract: agree it with the person who asked first.
  A card tool is only a binding: one path call that already exists, added when a person
  must see or act on its result in a card, agreed with the person who asked and recorded
  as an accepted decision.
- `mcp_apps::tests::mcp_apps_surface_is_gated` and
  `five_tools_named_by_verb_with_honest_hints` pin the listed tools. A change that makes
  either fail by adding anything but such a card binding is wrong: use a route instead.

## Check

Run the System MCP tests (`cargo test -p studio system_mcp`), then drive the new
path through the real MCP with [live-eval](../live-eval/SKILL.md).
