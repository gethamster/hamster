export const EMPHASIS_MARKS: RegExp;
export function readOutsideCode(text: string, read: (prose: string) => string): string;
export function splitFrontmatter(content: string): { meta: [string, string][]; body: string };
export function omitRepeatedTitle(body: string, title?: string): string;
export function markdownDocument(content: string, options?: { frontmatter?: boolean; omitTitle?: string }): { meta: [string, string][]; body: string };
export function unquote(value: string): string;
export function documentBody(body: string): { heading: string | null; body: string };
export function titledBody(content: string): string;
export function safeMarkdownImageSrc(src: unknown): string | null;
export function sameOriginSettingsHash(
  href: unknown,
  currentLocation?: { origin?: string; pathname?: string; href?: string } | null,
): string | null;
export function linkifySettingsPaths(markdown: string): string;
export function settingsParts(text: unknown): { text: string; href?: string }[];
export function markdownLinkLabels(text: unknown): string;
