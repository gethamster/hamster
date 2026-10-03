import { Calculator } from "./Calculator";
import { ExtraPreview } from "./ExtraPreviews";
import { useState } from "react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { createThread } from "./workflow.mjs";
type Thread = ReturnType<typeof createThread>;
export function Preview({ thread }: { thread: Thread }) {
  return (
    <section aria-label="App preview">
      <p className="app-preview-label">App preview</p>
      <div className="app-preview-canvas">
        {thread.previewKind === "calculator" ? (
          <Calculator key={`${thread.id}-${thread.revision}`} />
        ) : (
          <SamplePreview thread={thread} />
        )}
      </div>
    </section>
  );
}
function SamplePreview({ thread }: { thread: Thread }) {
  const [ideas, setIdeas] = useState([
    { id: 1, text: "Welcome the first teammate", done: false },
    { id: 2, text: "Collect feedback in one place", done: true },
  ]);
  const [text, setText] = useState("");
  if (thread.previewKind && thread.previewKind !== "ideas")
    return (
      <>
        <ExtraPreview kind={thread.previewKind} />
        {thread.feedback && (
          <p className="muted-note">
            Requested for v{thread.revision}: {thread.feedback}
          </p>
        )}
      </>
    );
  return (
    <div className="preview-app">
      <div className="preview-brand">
        <strong>Ideas inbox</strong>
        <span>{ideas.filter((i) => !i.done).length} open</span>
      </div>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (text.trim()) {
            setIdeas([
              ...ideas,
              { id: Date.now(), text: text.trim(), done: false },
            ]);
            setText("");
          }
        }}
      >
        <Input
          aria-label="New prototype idea"
          placeholder="What could be better?"
          value={text}
          maxLength={200}
          onChange={(e) => setText(e.target.value)}
        />
        <Button
          size="icon"
          type="submit"
          aria-label="Add prototype idea"
          disabled={!text.trim()}
        >
          <Plus size={16} />
        </Button>
      </form>
      <div className="idea-list">
        {ideas.map((i) => (
          <label key={i.id}>
            <input
              type="checkbox"
              checked={i.done}
              onChange={() =>
                setIdeas(
                  ideas.map((item) =>
                    item.id === i.id ? { ...item, done: !item.done } : item,
                  ),
                )
              }
            />
            <span className={i.done ? "completed" : ""}>{i.text}</span>
          </label>
        ))}
      </div>
      {thread.feedback && (
        <div className="revision-note">
          <strong>Requested in revision {thread.revision}</strong>
          <p>{thread.feedback}</p>
        </div>
      )}
    </div>
  );
}
