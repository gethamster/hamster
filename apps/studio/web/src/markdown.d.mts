export function splitFrontmatter(content: string): { meta: [string, string][]; body: string };
export function omitRepeatedTitle(body: string, title?: string): string;
export function markdownDocument(content: string, options?: { frontmatter?: boolean; omitTitle?: string }): { meta: [string, string][]; body: string };
