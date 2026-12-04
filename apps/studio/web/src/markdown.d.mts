export function splitFrontmatter(content: string): { meta: [string, string][]; body: string };
export function omitRepeatedTitle(body: string, title?: string): string;
export function markdownDocument(content: string, options?: { frontmatter?: boolean; omitTitle?: string }): { meta: [string, string][]; body: string };
export function unquote(value: string): string;
export function documentBody(body: string): { heading: string | null; body: string };
export function titledBody(content: string): string;
export function safeMarkdownImageSrc(src: unknown): string | null;
