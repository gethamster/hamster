import { useEffect, useRef, useState } from "react";
import { request } from "./api";
import { clearOperation, durableAction, pendingOperation } from "./agent-intelligence";
import { splitFrontmatter } from "./markdown.mjs";
import { useLocalDraft } from "./components/useLocalDraft";
import { toast } from "./components/ui/sonner";
import type { DocumentView } from "./knowledge-types";
import { userMessage } from "./api-errors.mjs";

/** What a changed document still needs before it can be saved. An unchanged one needs nothing, even with no title. */
function missingPart(values: { title: string; content: string }, saved: { title: string; content: string }) {
  if (values.title === saved.title && values.content === saved.content) return "";
  return !values.title.trim() ? "Enter a title." : !values.content.trim() ? "Enter document content." : "";
}

type Edit = { expectedRevision: string; title: string; content: string };
export function useKnowledgeDraft(projectId: string, view: DocumentView, onSaved: (view: DocumentView) => void) {
  const identity = `knowledge-edit:${projectId}:${view.document.id}`;
  const body = splitFrontmatter(view.document.content).body;
  const [title, setTitle, clearTitle] = useLocalDraft([projectId, "knowledge", view.document.id, "title"], view.document.title || "");
  const [content, setContent, clearContent] = useLocalDraft([projectId, "knowledge", view.document.id, "content"], body);
  const baseline = useRef({ title: view.document.title || "", content: body, revision: view.revision });
  const latest = useRef({ title, content }); latest.current = { title, content };
  const saving = useRef(false);
  const alive = useRef(true);
  const [version, setVersion] = useState(0);
  const [error, setError] = useState("");
  // What the last save stopped for. An edit that changes the answer clears it until the next save looks again.
  const [stoppedFor, setStoppedFor] = useState("");
  const missing = missingPart({ title, content }, baseline.current);
  if (stoppedFor && stoppedFor !== missing) setStoppedFor("");
  const editable = view.canEdit === true;
  const locked = !editable || !!error && !!pendingOperation(identity);
  const url = `/api/v1/projects/${projectId}/knowledge/documents/${view.document.id}`;

  async function save() {
    if (saving.current || !editable) return;
    const values = latest.current;
    const operation = pendingOperation<Edit>(identity);
    if (!operation && values.title === baseline.current.title && values.content === baseline.current.content) { setStoppedFor(""); return; }
    if (!values.title.trim() || !values.content.trim()) { setStoppedFor(missingPart(values, baseline.current)); return; }
    setStoppedFor("");
    if (values.title.trim().length > 200 || new TextEncoder().encode(values.content).length > 256 * 1024) {
      if (alive.current) setError("Keep the title under 200 characters and the document under 256 KB.");
      return;
    }
    const payload = operation?.value ?? { ...values, title: values.title.trim(), expectedRevision: baseline.current.revision };
    saving.current = true;
    if (alive.current) setError("");
    try {
      const result = await durableAction(identity, payload, operation => request<{ revision: string }>(url, {
        method: "PATCH", body: JSON.stringify({ ...operation.value, operationId: operation.operationId }),
      }));
      baseline.current = { title: payload.title, content: payload.content, revision: result.revision };
      if (latest.current.title.trim() === payload.title && latest.current.content === payload.content) {
        // Keep the draft until the canonical response updates its fallback value.
        try {
          const updated = await request<DocumentView>(url);
          onSaved(updated);
          if (alive.current && latest.current.title.trim() === payload.title && latest.current.content === payload.content) { clearTitle(); clearContent(); }
        } catch (failure) { if (alive.current) toast.warning("Changes saved, but the latest document could not be loaded. Refresh to see its activity.", { id: "knowledge:reload", description: userMessage(failure) }); }
      }
    } catch (failure) { if (alive.current) setError(userMessage(failure)); }
    finally { saving.current = false; if (alive.current) setVersion(value => value + 1); }
  }
  // A newer version read in the background (someone else's edit or decision) is not an edit here: while the person
  // has changed nothing, the draft shows the document itself, so it follows the new version instead of saving it.
  useEffect(() => {
    const next = { title: view.document.title || "", content: body, revision: view.revision };
    if (baseline.current.revision === next.revision || saving.current || pendingOperation(identity)) return;
    if (latest.current.title === next.title && latest.current.content === next.content) baseline.current = next;
  }, [view.revision, view.document.title, body, identity]);
  const flush = useRef(save); flush.current = save;
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; void flush.current(); };
  }, []);
  useEffect(() => {
    if (!editable || error) return;
    const timer = setTimeout(() => void save(), 800);
    return () => clearTimeout(timer);
  }, [title, content, version, editable, error]);

  async function discard() {
    try {
      const updated = await request<DocumentView>(url);
      clearOperation(identity); clearTitle(); clearContent();
      baseline.current = { title: updated.document.title || "", content: splitFrontmatter(updated.document.content).body, revision: updated.revision };
      if (alive.current) { onSaved(updated); setError(""); }
    } catch (failure) { if (alive.current) setError(userMessage(failure)); }
  }
  return { title: editable ? title : view.document.title || "", content: editable ? content : body,
    setTitle, setContent, save, error, missing: editable && !error && stoppedFor === missing ? missing : "", locked, discard };
}
