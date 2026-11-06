export type ThreadScreenshot = {
  id: string;
  index: number;
  caption: string;
  side?: "before" | "after";
  generation?: number;
  at?: string;
};
export type WalkthroughImage = { index: number; name: string; src: string };
export type Walkthrough = { key: string; rows: WalkthroughImage[][] };
export function walkthroughs(threadId: string, messages: { at?: string }[], shots: ThreadScreenshot[] | null | undefined): { index: number; walkthrough: Walkthrough }[];
