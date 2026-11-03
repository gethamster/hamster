import test from "node:test";
import assert from "node:assert/strict";
import { markdownBlocks, markdownDocument, parseInline, safeHref, splitFrontmatter } from "./markdown.mjs";

test("frontmatter yields top-level and extension fields without the body", () => {
  const { meta, body } = splitFrontmatter("---\ntype: Decision\ntitle: \"Keep checks\"\nsupabuild:\n  status: accepted\n  applies_to: [a]\n---\n# Body\n");
  assert.deepEqual(meta, [["type", "Decision"], ["title", "Keep checks"], ["supabuild.status", "accepted"], ["supabuild.applies_to", "[a]"]]);
  assert.equal(body, "# Body\n");
});

test("blocks cover headings, lists, code and paragraphs", () => {
  const blocks = markdownBlocks("# T\n\nOne\ntwo\n\n- a\n- b\n\n```\n<b>x</b>\n```\n");
  assert.deepEqual(blocks.map(b => b.kind), ["heading", "paragraph", "list", "code"]);
  assert.equal(blocks[3].text, "<b>x</b>");
});

test("unsafe link schemes render as text", () => {
  assert.equal(safeHref("javascript:alert(1)"), null);
  assert.equal(safeHref("../decisions/a.md"), "../decisions/a.md");
  assert.deepEqual(parseInline("[x](javascript:alert(1))")[0].kind, "text");
  assert.deepEqual(parseInline("see `code` and **b**").map(p => p.kind), ["text", "code", "text", "strong"]);
});

test("a double-backtick code span keeps the backticks inside it", () => {
  assert.deepEqual(parseInline("returning `` `Hello, ${name}!` `` and `a.js` (`\"x\"`)"), [
    { kind: "text", text: "returning " },
    { kind: "code", text: "`Hello, ${name}!`" },
    { kind: "text", text: " and " },
    { kind: "code", text: "a.js" },
    { kind: "text", text: " (" },
    { kind: "code", text: "\"x\"" },
    { kind: "text", text: ")" },
  ]);
  assert.deepEqual(parseInline("an unclosed ` stays text"), [{ kind: "text", text: "an unclosed ` stays text" }]);
});

test("underscores inside words stay literal; word-edge underscores emphasise", () => {
  const name = "IMG_20250914_183022_HDR_portrait_edited_edited.HEIC";
  assert.deepEqual(parseInline(`see ${name}`), [{ kind: "text", text: `see ${name}` }]);
  assert.deepEqual(parseInline("snake_case_name and über_größe_x"), [{ kind: "text", text: "snake_case_name and über_größe_x" }]);
  assert.deepEqual(parseInline("an _emphasised_ word"), [
    { kind: "text", text: "an " },
    { kind: "em", text: "emphasised" },
    { kind: "text", text: " word" },
  ]);
});

test("chat text keeps a leading --- block; files still parse frontmatter", () => {
  const reply = "---\nImportant finding\n---\nrest";
  const chat = markdownDocument(reply, { frontmatter: false });
  assert.deepEqual(chat.meta, []);
  assert.deepEqual(chat.blocks.map(b => b.kind), ["rule", "paragraph", "rule", "paragraph"]);
  assert.equal(chat.blocks[1].inline[0].text, "Important finding");
  const file = markdownDocument("---\ntitle: A\n---\nBody");
  assert.deepEqual(file.meta, [["title", "A"]]);
  assert.deepEqual(file.blocks.map(b => b.kind), ["paragraph"]);
});

test("omitTitle drops only a leading H1 that exactly repeats the title", () => {
  const kinds = (content, options) => markdownDocument(content, options).blocks.map(b => b.kind);
  assert.deepEqual(kinds("# Use Postgres\n\nBody", { omitTitle: " Use Postgres " }), ["paragraph"]);
  assert.deepEqual(kinds("## Use Postgres\n\nBody", { omitTitle: "Use Postgres" }), ["heading", "paragraph"]);
  assert.deepEqual(kinds("# Something else\n\nBody", { omitTitle: "Use Postgres" }), ["heading", "paragraph"]);
  assert.deepEqual(kinds("---\ntitle: Use Postgres\n---\n# Use Postgres\nBody", { omitTitle: "Use Postgres" }), ["paragraph"]);
  assert.deepEqual(kinds("# Use Postgres", { omitTitle: "  " }), ["heading"]);
});
