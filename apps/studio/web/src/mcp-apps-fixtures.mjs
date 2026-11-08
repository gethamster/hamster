/** A fixture in src/mcp-apps/fixtures as the tool result Studio sends: its `{origin}` and `{project}` filled in, a
 * working capture dated 12 s before `now` so its elapsed time reads as live, the thread fixtures' shared walkthrough
 * (fixtures/walkthrough.json, `walkthrough`) put in place, widget-only as Studio sends it, and its one content item
 * the same JSON as its structuredContent (a host without structuredContent reads it instead), written here so it
 * can't drift. Studio's thread results also carry a next-step line and the walkthrough's caption and image blocks
 * (`with_walkthrough`); the card draws the walkthrough from `_meta`, so fixtures leave them out. The card harness and
 * Studio's MCP Apps index both serve fixtures through this. */
export function shapedResult(text, { origin, project, walkthrough, now = Date.now() }) {
  const result = JSON.parse(text.replaceAll("{origin}", origin).replaceAll("{project}", project));
  if (result.structuredContent?.status === "working") result.structuredContent.createdAt = new Date(now - 12_000).toISOString();
  if (result._meta?.["supabuild/walkthrough"] === "{walkthrough}") result._meta["supabuild/walkthrough"] = walkthrough;
  result.content = [{ type: "text", text: JSON.stringify(result.structuredContent) }];
  return result;
}
