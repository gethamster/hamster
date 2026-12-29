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
    .replace("./markdown.mjs", markdownUrl)
    .replace("./hooks/useOverflows", new URL("./hooks/useOverflows.ts", import.meta.url).href);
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

test("MarkdownView opens same-origin Settings links in place on plain left-click and preserves modifier, footnote, and external links", async () => {
  const { MarkdownView } = await loadMarkdownView();
  const prevWindow = globalThis.window;
  const mockLocation = {
    origin: "https://noodler.tryhamster.dev",
    pathname: "/",
    href: "https://noodler.tryhamster.dev/#system&conversation=conv-1",
    hash: "#system&conversation=conv-1",
  };
  globalThis.window = { location: mockLocation };
  try {
    const mdEl = findReactMarkdownElement(MarkdownView.type({ content: "Hello", frontmatter: false, compact: true }));
    const Anchor = mdEl.props.components.a;

    // 1. Same-origin Settings link: no target="_blank", plain left-click sets window.location.hash.
    const settingsLink = Anchor({
      href: "https://noodler.tryhamster.dev/#settings/agents",
      children: "Settings → Personal → Agents",
    });
    assert.equal(settingsLink.type, "a");
    assert.equal(settingsLink.props.href, "https://noodler.tryhamster.dev/#settings/agents");
    assert.equal(settingsLink.props.target, undefined);
    assert.equal(settingsLink.props.rel, undefined);
    assert.equal(typeof settingsLink.props.onClick, "function");

    let prevented = false;
    settingsLink.props.onClick({
      defaultPrevented: false,
      button: 0,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      preventDefault: () => { prevented = true; },
    });
    assert.equal(prevented, true);
    assert.equal(mockLocation.hash, "#settings/agents");

    // Modifier-click and middle-click are not intercepted.
    mockLocation.hash = "#system&conversation=conv-1";
    for (const ev of [
      { button: 0, metaKey: true },
      { button: 0, ctrlKey: true },
      { button: 0, shiftKey: true },
      { button: 0, altKey: true },
      { button: 1 },
    ]) {
      let modPrevented = false;
      settingsLink.props.onClick({
        defaultPrevented: false,
        metaKey: false,
        ctrlKey: false,
        shiftKey: false,
        altKey: false,
        ...ev,
        preventDefault: () => { modPrevented = true; },
      });
      assert.equal(modPrevented, false);
      assert.equal(mockLocation.hash, "#system&conversation=conv-1");
    }

    // 2. Cross-origin Settings link and non-settings same-origin link keep target="_blank".
    for (const href of [
      "https://foundry.tryhamster.com/#settings/agents",
      "https://noodler.tryhamster.dev/threads/123",
    ]) {
      const ext = Anchor({ href, children: "Link" });
      assert.equal(ext.props.target, "_blank");
      assert.equal(ext.props.rel, "noreferrer noopener");
    }

    // 3. Bare `#fragment` footnote link has no target="_blank" and handles click in place.
    const footnote = Anchor({ href: "#user-content-fn-1", children: "1" });
    assert.equal(footnote.props.target, undefined);
    assert.equal(typeof footnote.props.onClick, "function");
  } finally {
    if (prevWindow === undefined) delete globalThis.window;
    else globalThis.window = prevWindow;
  }
});
