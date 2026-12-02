export type EvidenceMedia = {
  id: string;
  kind: 'image' | 'video' | 'html';
  mediaType: string;
  caption: string;
  width?: number | null;
  height?: number | null;
  posterId?: string | null;
  uploadedBy: string;
  readyAt?: string | null;
};
export type EvidenceAttachment = {
  id: string;
  mediaId: string;
  target: string;
  side?: 'before' | 'after' | null;
  pair?: string | null;
  source: string;
  headSha?: string | null;
  attachedBy: string;
  attachedAt: string;
};
export type Evidence = { media: EvidenceMedia; attachment: EvidenceAttachment };
export function changeTarget(id: string | null | undefined): string | null;
export function buildTarget(id: string | null | undefined): string | null;
export function takenAt(attachment: { headSha?: string | null } | null | undefined, headSha: string | null | undefined): string | null;
export function evidenceRows(shown: Evidence[]): Evidence[][];
export function mediaLinks(media: { id: string; kind: string; posterId?: string | null }): { src: string; still: string | null };
export function captionFromFile(name: string | null | undefined): string;
export const EVIDENCE_TYPES: string[];
export function hasAttachedEvidence(check?: { attached?: number | null } | null): boolean;
export type BlockedReasonSummary = {
  collapsible: boolean;
  summary: string;
  full: string;
  items: string[];
  expandLabel: string;
};
export function summarizeBlockedReason(reason?: string | null): BlockedReasonSummary;
