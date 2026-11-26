import { useEffect, useId, useRef, useState } from "react";
import { post } from "./api";
import { durableAction, pendingOperation } from "./agent-intelligence";
import { useLocalDraft } from "./components/useLocalDraft";
import { DocumentToolbar } from "./components/DocumentToolbar";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { MarkdownView } from "./MarkdownView";
import { splitFrontmatter } from "./markdown.mjs";
import { Button } from "./components/ui/button";
import { userMessage } from "./api-errors.mjs";

type NewDocument = { id: string; title: string; content: string };
const maxBytes = 256 * 1024;

export function KnowledgeEditor({ projectId, onCreated, onClose }: { projectId: string; onCreated: (id: string, open: boolean) => void; onClose: () => void }) {
  const identity = `knowledge-create:${projectId}`;
  const [title, setTitle, clearTitle, copyTitle] = useLocalDraft([projectId, "knowledge", "new", "title"]);
  const [content, setContent, clearContent, copyContent] = useLocalDraft([projectId, "knowledge", "new", "content"]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const errorId = useId();
  const saving = useRef(false);
  const created = useRef(false);
  const latest = useRef({ title, content, copyTitle, copyContent });
  latest.current = { title, content, copyTitle, copyContent };
  const alive = useRef(true);
  const pending = pendingOperation<NewDocument>(identity);
  const locked = !!pending && !busy;

  async function create() {
    if (saving.current || created.current) return;
    const value = pendingOperation<NewDocument>(identity)?.value ?? { id: crypto.randomUUID(), title: latest.current.title.trim(), content: latest.current.content };
    if (!value.title || !value.content.trim()) return;
    if (value.title.length > 200) { setError("Keep the title under 200 characters."); return; }
    if (new TextEncoder().encode(value.content).length > maxBytes) { setError("Keep the document smaller than 256 KB."); return; }
    saving.current = true;
    setBusy(true); setError("");
    try {
      const result = await durableAction(identity, value, operation => post<{ id: string }>(
        `/api/v1/projects/${projectId}/knowledge/documents`, { ...operation.value, operationId: operation.operationId },
      ));
      created.current = true;
      latest.current.copyTitle([projectId, "knowledge", result.id, "title"]);
      latest.current.copyContent([projectId, "knowledge", result.id, "content"]);
      clearTitle(); clearContent();
      onCreated(result.id, alive.current);
    } catch (failure) { if (alive.current) setError(userMessage(failure)); }
    finally { saving.current = false; if (alive.current) setBusy(false); }
  }
  const flush = useRef(create); flush.current = create;
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; void flush.current(); };
  }, []);

  return <form className="knowledge-editor grid gap-4" aria-describedby={error ? errorId : undefined} onSubmit={event => { event.preventDefault(); void create(); }}>
    <DocumentToolbar docked={false} onDocument={() => {}} onClose={() => { void create(); onClose(); }} />
    <InlineDocumentField title autoFocus value={title} onChange={setTitle} onCommit={() => void create()} label="Document title" placeholder="Untitled" readOnly={locked} />
    <InlineDocumentField value={content} onChange={setContent} onCommit={() => void create()} label="Document content" placeholder="Start writing" readOnly={locked} renderValue={value => <MarkdownView content={splitFrontmatter(value).body} frontmatter={false} />} />
    {error && <p id={errorId} role="alert">{error}</p>}
    {!busy && (error || pending) && <div><Button type="submit">Retry</Button></div>}
  </form>;
}
