/** When the thread fixtures' shared walkthrough was taken. */
const WALKTHROUGH_AT = "2026-12-01T16:00:00Z";

/** A fixture in src/mcp-apps/fixtures as the tool result Studio sends: its `{origin}` and `{project}` filled in, a
 * working capture dated 12 s before `now` so its elapsed time reads as live, the thread fixtures' shared walkthrough
 * (fixtures/walkthrough.json, `walkthrough`) put in place as the card's media, widget-only as Studio sends it and listed in the read, and its one content item
 * the same JSON as its structuredContent (a host without structuredContent reads it instead), written here so it
 * can't drift. Studio's thread results also carry a next-step line and the walkthrough's caption and image blocks
 * (`with_walkthrough`); the card draws the media from `_meta`, so fixtures leave them out. The card harness and
 * Studio's MCP Apps index both serve fixtures through this. */
export function shapedResult(text, { origin, project, walkthrough, now = Date.now() }) {
  const result = JSON.parse(text.replaceAll("{origin}", origin).replaceAll("{project}", project));
  if (result.structuredContent?.status === "working") result.structuredContent.createdAt = new Date(now - 12_000).toISOString();
  if (result._meta?.["supabuild/media"] === "{media}") {
    result._meta["supabuild/media"] = walkthrough.map((item, index) => ({ id: `fixture-${index}`, kind: "image", source: "walkthrough", ...item }));
    // The read lists the same items, which the full page places on its timeline.
    result.structuredContent.media ??= walkthrough.map(({ caption, side = null }, index) => ({
      id: `fixture-${index}`, kind: "image", caption, side, pair: null, at: WALKTHROUGH_AT, by: null, source: "walkthrough", generation: 1, index,
    }));
  }
  result.content = [{ type: "text", text: JSON.stringify(result.structuredContent) }];
  return result;
}

/** Puts `set` over a fixture's structuredContent by dotted path, as a flow step shows its own copy on a shared fixture.
 * A path that names nothing throws, so the copy can't silently miss. */
export function putOver(content, set, name) {
  for (const [path, value] of Object.entries(set)) {
    const keys = path.split(".");
    const last = keys.pop();
    const at = keys.reduce((node, key) => node[key], content);
    if (!(last in at)) throw new Error(`Fixture ${name} has no ${path}`);
    at[last] = value;
  }
}
