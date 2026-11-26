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
export function walkthroughs(threadId: string, messages: { at?: string }[], shots: ThreadScreenshot[] | null | undefined): { index: number; at: string | null; walkthrough: Walkthrough }[];
export type WalkthroughItem = { side: "Before" | "After" | undefined; image: WalkthroughImage };
export function walkthroughImage(index: number, caption: unknown, side: unknown, src: string): WalkthroughItem | null;
export function walkthroughRows(items: WalkthroughItem[]): WalkthroughImage[][];
