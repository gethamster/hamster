export type StartImage = {
  sandboxId: string;
  generation?: number;
  source: "snapshot" | "operator" | "thread-image";
  image: string;
  reason?: string | null;
  promoted?: boolean;
  projectName?: string | null;
  sourceCommit?: string | null;
  repository?: string | null;
  dependencyPreparation?: { status: string; reason?: string } | null;
  at?: string;
};
export function startImageLine(start: StartImage | null | undefined): string | null;
export function startImagePlacements(messages: { at?: string }[], starts: StartImage[] | null | undefined): { index: number; line: string; start: StartImage }[];
