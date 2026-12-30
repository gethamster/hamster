import { type ComponentProps, memo, useRef, useState } from "react";
import ReactMarkdown, { type Components, type ExtraProps } from "react-markdown";
import remarkGfm from "remark-gfm";
import { useOverflows } from "./hooks/useOverflows";
import { linkifySettingsPaths, markdownDocument, safeMarkdownImageSrc, sameOriginSettingsHash } from "./markdown.mjs";
import "./markdown-view.css";
import "./artifact-view.css";

const REMARK_PLUGINS = [remarkGfm];

// Every message renders GFM footnotes with the same ids, so look only inside this link's document.
function scrollToFragment(link: HTMLAnchorElement, href: string) {
  const fragment = href.slice(1);
  let id = fragment;
  try { id = decodeURIComponent(fragment); } catch { /* a malformed escape is looked up as written */ }
  link.closest(".markdown-view")?.querySelector(`#${CSS.escape(id)}`)?.scrollIntoView();
}

type MarkdownNode = NonNullable<ExtraProps["node"]>["children"][number];
const textOf = (node?: MarkdownNode): string => !node ? "" : "children" in node ? node.children.map(textOf).join("") : node.type === "text" ? node.value : "";

// A table wider than its column scrolls, so it takes a Tab stop and its header row names it.
function MarkdownTable({ node, ...props }: ComponentProps<"table"> & ExtraProps) {
  const ref = useRef<HTMLDivElement>(null);
  const scrolls = useOverflows(ref);
  const header = textOf(node?.children.find(child => child.type === "element" && child.tagName === "thead"));
  const name = header.split("\n").map(cell => cell.trim()).filter(Boolean).join(", ") || "Table";
  return <div ref={ref} className="markdown-table" {...(scrolls && { tabIndex: 0, role: "region", "aria-label": name })}><table {...props} /></div>;
}

// Allow only same-origin Studio media paths; external/untrusted image URLs render plain alt text with no <img> request.
// A picture the reader cannot open, or that is no longer kept, leaves a line in its place.
function MarkdownImage({ node: _, src, alt, ...props }: ComponentProps<"img"> & ExtraProps) {
  const [failed, setFailed] = useState<string | null>(null);
  const safeSrc = safeMarkdownImageSrc(src);
  if (!safeSrc) return <span className="markdown-image-fallback">{alt?.trim() || "External image blocked"}</span>;
  if (failed === safeSrc) return <span className="markdown-image-fallback">This picture is not available.</span>;
  return <img {...props} src={safeSrc} alt={alt ?? ""} onError={() => setFailed(safeSrc)} />;
}

// Headings shift down one level: the surrounding panel owns the page's h1.
const components: Components = {
  h1: ({ node: _, ...props }) => <h2 {...props} />,
  h2: ({ node: _, ...props }) => <h3 {...props} />,
  h3: ({ node: _, ...props }) => <h4 {...props} />,
  h4: ({ node: _, ...props }) => <h5 {...props} />,
  h5: ({ node: _, ...props }) => <h6 {...props} />,
  // The URL transform blanks unsafe schemes (javascript:, data:, ...); show those as plain text.
  // Studio routes on the hash, so a `#fragment` link (a GFM footnote) scrolls in place instead of navigating.
  // Same-origin Studio Settings links open the Settings modal in place on plain left-click while keeping full URLs and modifier-click new-tab behavior.
  a: ({ node: _, href, children, ...props }) => {
    if (!href) return <span>{children}</span>;
    if (href.startsWith("#")) {
      return <a {...props} href={href} onClick={event => { event.preventDefault(); scrollToFragment(event.currentTarget, href); }}>{children}</a>;
    }
    const settingsHash = sameOriginSettingsHash(href);
    if (settingsHash) {
      return <a {...props} href={href} onClick={event => {
        if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        window.location.hash = settingsHash;
      }}>{children}</a>;
    }
    return <a {...props} href={href} target="_blank" rel="noreferrer noopener">{children}</a>;
  },
  img: MarkdownImage,
  table: MarkdownTable,
};

/** Read-only OKF Markdown (CommonMark + GFM). Raw HTML is never interpreted, unsafe link
 * schemes are stripped by react-markdown's default URL transform, and external images are
 * blocked to prevent zero-click exfiltration (only same-origin Studio media paths render `<img>`).
 * `compact` renders a snippet (agent progress, questions) at UI body size instead of as a document.
 * `frontmatter={false}` is for chat text: a leading `---` block stays in the body instead of being parsed.
 * `omitTitle` drops what repeats the title the surrounding header already shows: a leading H1 or title line, and the frontmatter's title row. */
export const MarkdownView = memo(function MarkdownView({ content, frontmatter = true, compact = false, omitTitle, linkifySettings = false }: { content: string; frontmatter?: boolean; compact?: boolean; omitTitle?: string; linkifySettings?: boolean }) {
  const { meta, body } = markdownDocument(content, { frontmatter, omitTitle });
  const renderedBody = linkifySettings ? linkifySettingsPaths(body) : body;
  const Root = compact ? "div" : "article";
  return <Root className={compact ? "markdown-view markdown-view-compact" : "markdown-view"}>
    {meta.length > 0 && <dl className="markdown-frontmatter">
      {meta.map(([key, value]) => <div key={key}><dt>{key}</dt><dd>{value}</dd></div>)}
    </dl>}
    <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={components}>{renderedBody}</ReactMarkdown>
  </Root>;
});
