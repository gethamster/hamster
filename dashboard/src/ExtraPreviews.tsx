import { useState } from "react";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
export function ExtraPreview({ kind }: { kind: string }) {
  const [notes, setNotes] = useState([
    "Launch a small pilot with three people.",
    "Decision: keep the first version focused on search.",
  ]);
  const [draft, setDraft] = useState("");
  const [search, setSearch] = useState("");
  const [hours, setHours] = useState("40");
  const [rate, setRate] = useState("120");
  return (
    <div className="preview-app">
      <div className="preview-brand">
        <strong>
          {kind === "notes" ? "Decision notebook" : "Project estimate"}
        </strong>
        <span>Interactive sample</span>
      </div>
      {kind === "notes" ? (
        <>
          <h3>Make decisions easy to find.</h3>
          <Input
            aria-label="Search notes"
            placeholder="Search notes…"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (draft.trim()) {
                setNotes([...notes, draft.trim()]);
                setDraft("");
              }
            }}
          >
            <Input
              aria-label="New note"
              placeholder="Capture a decision…"
              maxLength={500}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
            />
            <Button type="submit" disabled={!draft.trim()}>Add note</Button>
          </form>
          <div className="sample-notes">
            {notes.map(
              (note, i) =>
                note.toLowerCase().includes(search.toLowerCase()) && (
                  <div key={i}>
                    <p>{note}</p>
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`Remove note ${i + 1}`}
                      onClick={() => setNotes(notes.filter((_, n) => n !== i))}
                    >
                      Remove
                    </Button>
                  </div>
                ),
            )}
            {!notes.some((n) =>
              n.toLowerCase().includes(search.toLowerCase()),
            ) && <p>No matching notes.</p>}
          </div>
        </>
      ) : (
        <>
          <h3>What will the first slice cost?</h3>
          <div className="estimate-inputs">
            <label>
              Estimated hours
              <Input
                aria-label="Estimated hours"
                type="number"
                min="0"
                max="100000"
                value={hours}
                onChange={(e) => setHours(e.target.value)}
              />
            </label>
            <label>
              Hourly rate ($)
              <Input
                aria-label="Hourly rate"
                type="number"
                min="0"
                max="100000"
                value={rate}
                onChange={(e) => setRate(e.target.value)}
              />
            </label>
          </div>
          <div className="estimate-total">
            {new Intl.NumberFormat("en-US", {
              style: "currency",
              currency: "USD",
              maximumFractionDigits: 0,
            }).format(
              Math.min(100000, Math.max(0, Number(hours) || 0)) *
                Math.min(100000, Math.max(0, Number(rate) || 0)),
            )}
          </div>
          <p>Estimated labor cost · excludes taxes and expenses</p>
        </>
      )}
    </div>
  );
}
