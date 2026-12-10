// Chief opens as a clean chat: one centred composer, a few starting points, and at most one
// quiet line when questions from Chief wait for an answer.
import type { ReactNode } from "react";
import { ArrowRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { START_THREAD_DESCRIPTION } from './first-run-copy';

const SUGGESTIONS = [
  "Catch me up on today",
  "What's waiting on me?",
  "Start a thread for an idea",
];

export function ChiefStart({ composer, notice, waiting, onSuggestion, onShowWaiting, onReopenSetup }: {
  composer: ReactNode;
  /** Shown instead of the heading, composer and starting points when Chief cannot answer. */
  notice?: ReactNode;
  waiting: number;
  onSuggestion: (text: string) => void;
  onShowWaiting: () => void;
  onReopenSetup?: () => void;
}) {
  return <div className="flex flex-col items-center gap-5 pb-16">
    {notice || <>
      <h2 className="m-0 text-center text-2xl font-semibold">Start a thread</h2>
      <p className="m-0 text-center text-sm text-muted-foreground">{START_THREAD_DESCRIPTION}</p>
      <div className="w-full">{composer}</div>
      <div className="flex flex-wrap justify-center gap-2">
        {SUGGESTIONS.map(text => <Button key={text} type="button" variant="outline" size="sm" className="font-normal text-muted-foreground hover:text-foreground" onClick={() => onSuggestion(text)}>{text}</Button>)}
      </div>
    </>}
    {waiting > 0 && <Button type="button" variant="ghost" size="sm" className="text-muted-foreground" onClick={onShowWaiting}>
      {waiting === 1 ? "1 question from Chief needs your answer" : `${waiting} questions from Chief need your answer`}<ArrowRight />
    </Button>}
    {onReopenSetup && <Button type="button" variant="ghost" size="sm" className="text-muted-foreground" onClick={onReopenSetup}>
      Finish setup<ArrowRight />
    </Button>}
  </div>;
}
