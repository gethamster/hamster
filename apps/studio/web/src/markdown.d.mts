export type Inline =
  | { kind: "text" | "code" | "strong" | "em"; text: string }
  | { kind: "link"; text: string; href: string };
export type Block =
  | { kind: "heading"; level: number; inline: Inline[] }
  | { kind: "paragraph" | "quote"; inline: Inline[] }
  | { kind: "code"; text: string }
  | { kind: "list"; ordered: boolean; items: Inline[][] }
  | { kind: "rule" };
export function splitFrontmatter(content: string): { meta: [string, string][]; body: string };
export function safeHref(href: string): string | null;
export function parseInline(text: string): Inline[];
export function markdownBlocks(body: string): Block[];
export function markdownDocument(content: string, options?: { frontmatter?: boolean; omitTitle?: string }): { meta: [string, string][]; blocks: Block[] };
