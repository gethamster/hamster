import { useEffect, useRef, useState } from "react";
import { Upload } from "lucide-react";
import { post } from "./api";
import { durableAction, pendingOperation } from "./agent-intelligence";
import { useLocalDraft } from "./components/useLocalDraft";
import { DocumentToolbar } from "./components/DocumentToolbar";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { MarkdownView } from "./MarkdownView";
import { splitFrontmatter } from "./markdown.mjs";
import { Button } from "./components/ui/button";
import { toast } from "./components/ui/sonner";
import { userMessage } from "./api-errors.mjs";

type NewDocument = { id: string; title: string; content: string };
const maxBytes = 256 * 1024;

export function KnowledgeEditor({ projectId, onCreated, onClose }: { projectId: string; onCreated: (id: string) => void; onClose: () => void }) {
  const identity = `knowledge-create:${projectId}`;
  const [title, setTitle, clearTitle] = useLocalDraft([projectId, "knowledge", "new", "title"]);
  const [content, setContent, clearContent] = useLocalDraft([projectId, "knowledge", "new", "content"]);
  const [metadata, setMetadata, clearMetadata] = useLocalDraft([projectId, "knowledge", "new", "metadata"]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const pending = pendingOperation<NewDocument>(identity);
  const locked = busy || !!pending;

  async function importFile(selected: File) {
    setError("");
    if (!/\.(md|markdown|txt)$/i.test(selected.name)) { setError("Choose a Markdown or text document."); return; }
    if (selected.size > maxBytes) { setError("Choose a document smaller than 256 KB."); return; }
    let bytes: ArrayBuffer;
    try { bytes = await selected.arrayBuffer(); }
    catch (failure) { if (alive.current) toast.error(userMessage(failure), { id: "knowledge:create" }); return; }
    let text: string;
    try { text = new TextDecoder("utf-8", { fatal: true }).decode(bytes); }
    catch { if (alive.current) setError("Save the file as UTF-8 and try again."); return; }
    if (!alive.current) return;
    setTitle(selected.name.replace(/\.(md|markdown|txt)$/i, "").slice(0, 200));
    const normalized = text.replace(/\r\n/g, "\n");
    const { body } = splitFrontmatter(normalized);
    setMetadata(normalized.slice(0, normalized.length - body.length));
    setContent(body);
  }

  async function create() {
    if (busy) return;
    const value = pending?.value ?? { id: crypto.randomUUID(), title: title.trim(), content: metadata + content };
    if (!value.title || !value.content.trim()) { setError("Add a title and content."); return; }
    if (new TextEncoder().encode(value.content).length > maxBytes) { setError("Keep the document smaller than 256 KB."); return; }
    setBusy(true); setError("");
    try {
      const result = await durableAction(identity, value, operation => post<{ id: string }>(
        `/api/v1/projects/${projectId}/knowledge/documents`, { ...operation.value, operationId: operation.operationId },
      ));
      clearTitle(); clearContent(); clearMetadata();
      if (alive.current) onCreated(result.id);
    } catch (failure) { if (alive.current) toast.error(userMessage(failure), { id: "knowledge:create" }); }
    finally { if (alive.current) setBusy(false); }
  }

  return <form className="knowledge-editor" onSubmit={event => { event.preventDefault(); void create(); }}>
    <DocumentToolbar onDocument={() => {}} onClose={onClose} trailing={[{ label: "Import document", icon: Upload, disabled: locked, onClick: () => file.current?.click() }]} />
    <input ref={file} type="file" accept=".md,.markdown,.txt,text/markdown,text/plain" hidden aria-label="Import knowledge document"
      onChange={event => { const selected = event.target.files?.[0]; if (selected) void importFile(selected); event.target.value = ""; }} />
    <InlineDocumentField title autoFocus value={pending?.value.title ?? title} onChange={setTitle} label="Document title" placeholder="Untitled" readOnly={locked} />
    <InlineDocumentField value={pending ? splitFrontmatter(pending.value.content).body : content} onChange={setContent} label="Document content" placeholder="Start writing" readOnly={locked} renderValue={value => <MarkdownView content={splitFrontmatter(value).body} frontmatter={false} />} />
    {error && <p role="alert">{error}</p>}
    <div><Button type="submit" disabled={busy || !(pending?.value.title ?? title).trim() || !(pending?.value.content ?? content).trim()}>{busy ? "Adding…" : pending ? "Retry" : "Add"}</Button></div>
  </form>;
}
