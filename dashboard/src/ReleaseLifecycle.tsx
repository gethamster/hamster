import { lifecycleFor } from "./lifecycle.mjs";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { formatHistoryDate } from "./history-timeline.mjs";
import { useState, type FormEvent } from "react";
import { Button } from "@/components/ui/button";
import { PanelAddAction } from "./components/PanelAddAction";
import { addReleaseSignal, releaseSignalsFor } from "./release-signals.mjs";
import { createThread } from "./workflow.mjs";
import "./release-lifecycle.css";

type Thread = ReturnType<typeof createThread>;

export function ReleaseLifecycle({
  thread,
  update,
  onError,
  onFollowUp,
}: {
  thread: Thread;
  update: (thread: Thread) => void;
  onError: (message: string) => void;
  onFollowUp: (text: string) => void;
}) {
  const [adding, setAdding] = useState(false);
  const [text, setText] = useState("");
  const signals = releaseSignalsFor(thread).filter((signal: { revision: number }) => signal.revision === lifecycleFor(thread).versions.find((v: any) => v.id === lifecycleFor(thread).currentVersionId)?.number).slice().sort((a: { at: string }, b: { at: string }) => Date.parse(b.at) - Date.parse(a.at));
  function save(event: FormEvent) {
    event.preventDefault();
    try {
      update(addReleaseSignal(thread, text));
      setText("");
      setAdding(false);
      onError("");
    } catch (error) {
      onError((error as Error).message);
    }
  }
  return (
    <section className="wp-release-section release-signals" aria-label="Signals">
      <PanelContentHeader title="Signals" actions={
        signals.length > 0 ? <PanelAddAction label="Add observation" open={adding} onToggle={() => setAdding(!adding)} /> : undefined
      } />
      {(adding || !signals.length) && (
        <form className="wp-form" onSubmit={save}>
          <label>
            Observation
            <textarea
              autoFocus={adding}
              value={text}
              onChange={(event) => setText(event.target.value)}
              maxLength={4000}
              placeholder="What are you noticing since release?"
              rows={3}
              required
            />
          </label>
          <Button type="submit" size="sm" disabled={!text.trim()}>
            Save
          </Button>
        </form>
      )}
      {signals.length > 0 && (
        <DividedList className="release-signal-list">
          {signals.map((signal: { id: string; text: string; at: string }) => (
            <li key={signal.id}>
              <p>{signal.text}</p>
              <div className="release-signal-meta">
                <time dateTime={signal.at}>
                  {formatHistoryDate(signal.at)}
                </time>
                {onFollowUp && (
                  <Button size="sm" variant="ghost" onClick={() => onFollowUp(signal.text)}>
                    Start follow-up
                  </Button>
                )}
              </div>
            </li>
          ))}
        </DividedList>
      )}
    </section>
  );
}
