import { useEffect, useRef, useState } from "react";
import { Upload } from "lucide-react";
import { post } from "./api";
import { durableAction, pendingOperation } from "./agent-intelligence";
import { useLocalDraft } from "./components/useLocalDraft";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "./components/ui/button";
import { Input } from "./components/ui/input";

type NewDocument = { id: string; title: string; content: string };
const maxBytes = 256 * 1024;

export function KnowledgeEditor({ projectId, onCreated }: { projectId: string; onCreated: (id: string) => void }) {
  const identity = `knowledge-create:${projectId}`;
  const [title, setTitle, clearTitle] = useLocalDraft([projectId, "knowledge", "new", "title"]);
  const [content, setContent, clearContent] = useLocalDraft([projectId, "knowledge", "new", "content"]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const pending = pendingOperation<NewDocument>(identity);
  const locked = busy || !!pending;

  async function importFile(selected: File) {
    setError("");
    try {
      if (!/\.(md|markdown|txt)$/i.test(selected.name)) throw new Error("Choose a Markdown or text document.");
      if (selected.size > maxBytes) throw new Error("Choose a document smaller than 256 KB.");
      const text = new TextDecoder("utf-8", { fatal: true }).decode(await selected.arrayBuffer());
      if (!alive.current) return;
      setTitle(selected.name.replace(/\.(md|markdown|txt)$/i, "").slice(0, 200));
      setContent(text);
    } catch (failure) { if (alive.current) setError((failure as Error).message); }
  }

  async function create() {
    if (busy) return;
    const value = pending?.value ?? { id: crypto.randomUUID(), title: title.trim(), content };
    if (!value.title || !value.content.trim()) { setError("Add a title and content."); return; }
    if (new TextEncoder().encode(value.content).length > maxBytes) { setError("Keep the document smaller than 256 KB."); return; }
    setBusy(true); setError("");
    try {
      const result = await durableAction(identity, value, operation => post<{ id: string }>(
        `/api/v1/projects/${projectId}/knowledge/documents`, { ...operation.value, operationId: operation.operationId },
      ));
      clearTitle(); clearContent();
      if (alive.current) onCreated(result.id);
    } catch (failure) { if (alive.current) setError((failure as Error).message); }
    finally { if (alive.current) setBusy(false); }
  }

  return <form className="knowledge-editor" onSubmit={event => { event.preventDefault(); void create(); }}>
    <PanelContentHeader title="New knowledge" actions={<Button type="button" variant="ghost" size="sm" disabled={locked} onClick={() => file.current?.click()}><Upload size={16} />Import</Button>} />
    <input ref={file} type="file" accept=".md,.markdown,.txt,text/markdown,text/plain" hidden aria-label="Import knowledge document"
      onChange={event => { const selected = event.target.files?.[0]; if (selected) void importFile(selected); event.target.value = ""; }} />
    <label>Title<Input autoFocus value={pending?.value.title ?? title} maxLength={200} readOnly={locked} onChange={event => setTitle(event.target.value)} required /></label>
    <label>Content<textarea value={pending?.value.content ?? content} readOnly={locked} onChange={event => setContent(event.target.value)} required /></label>
    {error && <p role="alert">{error}</p>}
    <div><Button type="submit" disabled={busy || !(pending?.value.title ?? title).trim() || !(pending?.value.content ?? content).trim()}>{busy ? "Adding…" : pending ? "Retry" : "Add"}</Button></div>
  </form>;
}
