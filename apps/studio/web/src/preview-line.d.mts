export type ThreadPreview = {
  port: number;
  name?: string;
  active?: boolean;
  generation?: number;
  sandboxId?: string;
  at?: string;
};
export type PreviewLineValue = { label: string; href: string | null };
export function previewLine(threadId: string, preview: ThreadPreview | null | undefined): PreviewLineValue | null;
export function previewPlacements(threadId: string, messages: { at?: string }[], previews: ThreadPreview[] | null | undefined): { index: number; line: PreviewLineValue; preview: ThreadPreview }[];
