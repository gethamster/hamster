export type ThreadPreview = {
  port: number;
  name?: string;
  active?: boolean;
  canOpen?: boolean;
  generation?: number;
  sandboxId?: string;
  at?: string;
};
export type PreviewLineValue = { label: string; active: boolean; href: string | null; wake: string | null };
export function previewLine(threadId: string, preview: ThreadPreview | null | undefined, named?: boolean): PreviewLineValue | null;
export function previewPlacements(threadId: string, messages: { at?: string }[], previews: ThreadPreview[] | null | undefined): { index: number; line: PreviewLineValue; preview: ThreadPreview }[];
