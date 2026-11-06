/** A fixture in src/mcp-apps/fixtures as the tool result Studio sends: its `{origin}` and `{project}` filled in, a
 * working capture dated 12 s before `now` so its elapsed time reads as live, the thread fixtures' shared walkthrough
 * (fixtures/walkthrough.json, `walkthrough`) put in place, widget-only as Studio sends it, and its first content item
 * the same JSON as its structuredContent (a host without structuredContent reads it instead), written here so it
 * can't drift. A fixture's other blocks (a delivered thread's walkthrough image) follow it as Studio sends them. The
 * card harness and Studio's MCP Apps index both serve fixtures through this. */
export function shapedResult(text, { origin, project, walkthrough, now = Date.now() }) {
  const result = JSON.parse(text.replaceAll("{origin}", origin).replaceAll("{project}", project));
  if (result.structuredContent?.status === "working") result.structuredContent.createdAt = new Date(now - 12_000).toISOString();
  if (result._meta?.["supabuild/walkthrough"] === "{walkthrough}") result._meta["supabuild/walkthrough"] = walkthrough;
  result.content = [{ type: "text", text: JSON.stringify(result.structuredContent) }, ...(result.content ?? []).filter(block => block.type !== "text")];
  return result;
}
