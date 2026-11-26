import { BookOpen, FileText, Flag, Lightbulb, Scale, Sparkles, StickyNote, Target, TriangleAlert, type LucideIcon } from "lucide-react";
import type { KnowledgeKind } from "./knowledge-kind.mjs";

/** Each kind of knowledge its own mark, the same on every page, so a list of them reads at a glance. */
const KIND_ICONS: Partial<Record<KnowledgeKind, LucideIcon>> = {
  decision: Scale, scope: Target, lesson: Lightbulb, result: Flag, concern: TriangleAlert, feature: Sparkles, term: BookOpen, note: StickyNote,
};

/** The mark for a knowledge kind or type; any other kind is a page. */
export function knowledgeIcon(kind?: string | null): LucideIcon {
  const key = kind?.toLowerCase() ?? "";
  return (Object.hasOwn(KIND_ICONS, key) && KIND_ICONS[key as KnowledgeKind]) || FileText;
}
