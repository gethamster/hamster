import type { ThreadCommand } from "./api";
import { useLocalDraft } from "./components/useLocalDraft";
import { lifecycleFor } from "./lifecycle.mjs";
import { DividedList } from "./components/DividedList";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { formatHistoryDate } from "./history-timeline.mjs";
import { useState } from "react";
import { ChatComposer } from "./components/ChatComposer";
import { Button } from "@/components/ui/button";
import { PanelAddAction } from "./components/PanelAddAction";
import { addReleaseSignal, releaseSignalsFor } from "./release-signals.mjs";
import type { ThreadDetail } from "./thread-shapes";
import "./release-lifecycle.css";
import { runAction } from "./run-action";
import { useThreadAction } from "./thread-action";

export function ReleaseLifecycle({
  thread,
  command,
  currentUserId,
  onFollowUp,
}: {
  thread: ThreadDetail;
  command: ThreadCommand;
  currentUserId: string;
  /** Starts a follow-up discussion from a signal; resolves once it exists. */
  onFollowUp: (text: string) => Promise<void>;
}) {
  const [adding, setAdding] = useState(false);
  const [text, setText, clearText] = useLocalDraft([thread.id,"release",lifecycleFor(thread).currentVersionId,"signal"]);
  const [error, setError] = useState("");
  const [followingUp, setFollowingUp] = useState(false);
  const runThreadAction = useThreadAction();
  async function followUp(signalText: string) {
    setFollowingUp(true);
    await runThreadAction(() => onFollowUp(signalText), { toastId: "lifecycle:follow-up" });
    setFollowingUp(false);
  }
  const signals = releaseSignalsFor(thread).filter((signal: { revision: number }) => signal.revision === lifecycleFor(thread).versions.find((v: any) => v.id === lifecycleFor(thread).currentVersionId)?.number).slice().sort((a: { at: string }, b: { at: string }) => Date.parse(b.at) - Date.parse(a.at));
  async function save() {
    setError("");
    if (await runAction(() => command("finding",{text}), { onFormError: setError }) !== 'ok') return;
    clearText();
    setAdding(false);
  }
  return (
    <section className="wp-release-section release-signals" aria-label="Signals">
      <PanelContentHeader title="Signals" actions={
        signals.length > 0 ? <PanelAddAction label="Add observation" open={adding} onToggle={() => setAdding(!adding)} /> : undefined
      } />
      {(adding || !signals.length) && (
        <ChatComposer
          label="Observation"
          value={text}
          submitLabel="Save observation"
          onSubmit={save}
          error={error}
          textareaProps={{
            autoFocus: adding,
            onChange: event => setText(event.target.value),
            placeholder: "What are you noticing?",
          }}
        />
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
                <Button size="sm" variant="ghost" disabled={followingUp} onClick={() => void followUp(signal.text)}>
                  Start follow-up
                </Button>
              </div>
            </li>
          ))}
        </DividedList>
      )}
    </section>
  );
}
