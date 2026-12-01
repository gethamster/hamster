export type LessonMeasure = {
  threads: { served: number; servedToDeliveries?: number; servedToLocalSessions?: number; opened: number; cited: number };
  ended?: { merged?: number; rejected?: number; reworked?: number; deliveryFailed?: number; retried?: number };
  worthALook?: { reason: string; text: string }[];
  note?: string;
};
export function lessonMeasureLines(measure: LessonMeasure | null | undefined): { lines: string[]; flags: string[]; note: string | null } | null;
