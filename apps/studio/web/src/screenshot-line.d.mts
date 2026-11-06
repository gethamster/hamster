export type ThreadScreenshot = {
  id: string;
  label: "before" | "after";
  generation?: number;
  at?: string;
};
export type ScreenshotImage = { name: string; src: string };
export type ScreenshotPair = { key: string; before: ScreenshotImage | null; after: ScreenshotImage | null };
export function screenshotPairs(threadId: string, messages: { at?: string }[], shots: ThreadScreenshot[] | null | undefined): { index: number; pair: ScreenshotPair }[];
