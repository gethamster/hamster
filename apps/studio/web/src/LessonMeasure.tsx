import { Badge } from "./components/ui/badge";
import { Card } from "./components/ui/card";
import { lessonMeasureLines, type LessonMeasure } from "./lesson-measure.mjs";

/**
 * How a lesson did on the threads it reached: served, opened, cited, and how that work ended.
 * A lesson worth a look says why; a person decides what to do with it.
 */
export function LessonMeasureCard({ measure }: { measure: LessonMeasure }) {
  const words = lessonMeasureLines(measure);
  if (!words) return null;
  return <Card size="sm" className="my-4 gap-2 bg-muted px-4" role="region" aria-label="How this lesson is used">
    <div className="flex flex-wrap items-center gap-2">
      <strong className="font-medium">How this lesson is used</strong>
      {words.flags.length > 0 && <Badge variant="destructive">Worth a look</Badge>}
    </div>
    {words.flags.length > 0 && <ul className="m-0 flex list-none flex-col gap-1 p-0 text-sm" aria-label="Why it is worth a look">
      {words.flags.map(flag => <li key={flag} className="wrap-anywhere">{flag}</li>)}
    </ul>}
    <ul className="m-0 flex list-none flex-col gap-1 p-0 text-sm" aria-label="Counts">
      {words.lines.map(line => <li key={line} className="wrap-anywhere">{line}</li>)}
    </ul>
    {words.note && <p className="m-0 text-xs text-muted-foreground wrap-anywhere">{words.note}</p>}
  </Card>;
}
