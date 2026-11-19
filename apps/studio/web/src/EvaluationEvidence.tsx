import { MarkdownView } from "./MarkdownView";

/** Current verdict evidence plus the original verification records, without copying the ledger. */
export function EvaluationEvidence({ note, records = [] }: {
  note: string;
  records?: { title: string; content: string }[];
}) {
  return <div className="journey-scenario-note" aria-label="Recorded evaluation evidence">
    <h5>Recorded evidence</h5>
    <MarkdownView content={note} frontmatter={false} compact />
    {records.length > 0 && <details className="journey-evidence-records">
      <summary>Inspect {records.length} verification {records.length === 1 ? "record" : "records"}</summary>
      <p>The checklist is the current verdict. These original records preserve receipts, source revisions, validation, earlier failures and subsequent verification.</p>
      {records.map(record => <details className="journey-evidence-record" key={record.title}>
        <summary>{record.title}</summary>
        <MarkdownView content={record.content} frontmatter={false} compact />
      </details>)}
    </details>}
  </div>;
}
