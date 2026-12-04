import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { transformWithOxc } from "vite";
import remarkGfm from "remark-gfm";

async function loadMarkdownView() {
  const sourceUrl = new URL("./MarkdownView.tsx", import.meta.url);
  const markdownUrl = new URL("./markdown.mjs", import.meta.url).href;
  const source = readFileSync(sourceUrl, "utf8")
    .replace(/^import\s+["']\.\/[^"']+\.css["'];?\s*$/gm, "")
    .replace("./markdown.mjs", markdownUrl);
  const { code } = await transformWithOxc(source, "MarkdownView.tsx", {
    lang: "tsx",
    jsx: { runtime: "automatic" },
  });
  const resolved = code.replace(
    /from\s+"(react|react\/jsx-runtime|react-markdown|remark-gfm)"/g,
    (_, specifier) => `from "${import.meta.resolve(specifier)}"`,
  );
  return import(`data:text/javascript;base64,${Buffer.from(resolved).toString("base64")}`);
}

function findReactMarkdownElement(node) {
  if (!node || typeof node !== "object") return null;
  if (node.props?.remarkPlugins) return node;
  const children = node.props?.children;
  if (Array.isArray(children)) {
    for (const child of children) {
      const found = findReactMarkdownElement(child);
      if (found) return found;
    }
  } else if (children) {
    return findReactMarkdownElement(children);
  }
  return null;
}

test("MarkdownView is wrapped in React.memo so unchanged props skip re-renders", async () => {
  const { MarkdownView } = await loadMarkdownView();
  assert.equal(MarkdownView.$$typeof, Symbol.for("react.memo"));
  assert.equal(typeof MarkdownView.type, "function");
  assert.equal(MarkdownView.compare, null);
});

test("MarkdownView reuses a module-scoped remarkPlugins array and components map across renders", async () => {
  const { MarkdownView } = await loadMarkdownView();
  const first = findReactMarkdownElement(MarkdownView.type({ content: "Hello **world**", frontmatter: false, compact: true }));
  const second = findReactMarkdownElement(MarkdownView.type({ content: "Another message", frontmatter: false, compact: true }));
  assert.ok(first, "expected ReactMarkdown element in first render");
  assert.ok(second, "expected ReactMarkdown element in second render");
  assert.equal(first.props.remarkPlugins, second.props.remarkPlugins);
  assert.deepEqual(first.props.remarkPlugins, [remarkGfm]);
  assert.equal(first.props.components, second.props.components);
});
