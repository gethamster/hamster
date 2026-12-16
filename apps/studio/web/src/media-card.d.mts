import type { Walkthrough } from "./walkthrough-line.mjs";

/** One of a thread's media items, as the thread detail lists it (`media`). */
export type ThreadMedia = {
  id: string;
  attachmentId: string;
  kind: "image" | "video" | "html";
  mediaType: string;
  caption: string;
  width?: number | null;
  height?: number | null;
  posterId?: string | null;
  side?: "before" | "after" | null;
  pair?: string | null;
  source: "upload" | "walkthrough" | "local" | "composer" | "chief";
  generation?: number | null;
  index?: number | null;
  byId: string;
  by?: string | null;
  at: string;
  changes?: { changeId: string; headSha?: string | null }[];
};
export type MediaTileImage = { key: string; kind: "image" | "video" | "html"; name: string; src: string; poster?: string; width?: number; height?: number; shareable?: boolean };
export type MediaCardModel = { key: string; label: string | null; by: string | null; count: number; rows: MediaTileImage[][] };
export const GROUP_WINDOW_MS: number;
export function videoPreviewSrc(src: string, poster?: string | null): string;
export function mediaTile(item: unknown): { side?: "Before" | "After"; pair?: string; image: MediaTileImage } | null;
export function mediaRows(tiles: { side?: "Before" | "After"; pair?: string; image: MediaTileImage }[]): MediaTileImage[][];
export function mediaCards(messages: { at?: string }[], media: ThreadMedia[] | null | undefined, shownWith?: ReadonlySet<string>, breaks?: readonly (string | null | undefined)[]): { index: number; at: string; card: MediaCardModel }[];
export function referencedMedia(messages: readonly { mediaIds?: string[] }[] | null | undefined): Set<string>;
export function messageMediaCard(message: { id?: string; mediaIds?: string[] }, media: ThreadMedia[] | null | undefined): MediaCardModel | null;
export function screenshotsOutsideMedia<T extends { id?: string }>(screenshots: T[] | null | undefined, media: ThreadMedia[] | null | undefined): T[];
export function walkthroughCard(walkthrough: Walkthrough): MediaCardModel;
