import type { ReactNode } from "react";
import { markdownDocument, type Inline } from "./markdown.mjs";
import "./markdown-view.css";
import "./artifact-view.css";

function inline(parts: Inline[]): ReactNode[] {
  return parts.map((part, index) => {
    switch (part.kind) {
      case "code": return <code key={index}>{part.text}</code>;
      case "strong": return <strong key={index}>{part.text}</strong>;
      case "em": return <em key={index}>{part.text}</em>;
      case "link": return <a key={index} href={part.href} target="_blank" rel="noreferrer noopener">{part.text}</a>;
      default: return part.text;
    }
  });
}

/** Read-only OKF Markdown. Raw HTML is never interpreted; agents author the files.
 * `compact` renders a snippet (agent progress, questions) at UI body size instead of as a document.
 * `frontmatter={false}` is for chat text: a leading `---` block stays in the body instead of being parsed.
 * `omitTitle` drops a leading H1 that repeats the title the surrounding header already shows. */
export function MarkdownView({ content, frontmatter = true, compact = false, omitTitle }: { content: string; frontmatter?: boolean; compact?: boolean; omitTitle?: string }) {
  const { meta, blocks: parsed } = markdownDocument(content, { frontmatter });
  const first = parsed[0];
  const repeatsTitle = !!omitTitle?.trim() && first?.kind === "heading" && first.level === 1 && first.inline.map(part => part.text).join("").trim() === omitTitle.trim();
  const blocks = repeatsTitle ? parsed.slice(1) : parsed;
  const Root = compact ? "div" : "article";
  return <Root className={compact ? "markdown-view markdown-view-compact" : "markdown-view"}>
    {meta.length > 0 && <dl className="markdown-frontmatter">
      {meta.map(([key, value]) => <div key={key}><dt>{key}</dt><dd>{value}</dd></div>)}
    </dl>}
    {blocks.map((block, index) => {
      switch (block.kind) {
        case "heading": {
          const Tag = `h${Math.min(block.level + 1, 6)}` as "h2";
          return <Tag key={index}>{inline(block.inline)}</Tag>;
        }
        case "code": return <pre key={index}><code>{block.text}</code></pre>;
        case "list": {
          const Tag = block.ordered ? "ol" : "ul";
          return <Tag key={index}>{block.items.map((item, i) => <li key={i}>{inline(item)}</li>)}</Tag>;
        }
        case "quote": return <blockquote key={index}>{inline(block.inline)}</blockquote>;
        case "rule": return <hr key={index} />;
        default: return <p key={index}>{inline(block.inline)}</p>;
      }
    })}
  </Root>;
}
