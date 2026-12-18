import { useEffect, useRef, useState } from "react";
import { Plug } from "lucide-react";
import { isTransientError, post, request } from "../api";
import { DetailRow } from "../components/DetailRow";
import { ConfirmInline } from "../components/ConfirmInline";
import { DividedList } from "../components/DividedList";
import { Button } from "../components/ui/button";
import { failedReadOutcome, userMessage } from "../api-errors.mjs";
import { reloadWarning } from "../admin/AdminControls";
import { runAction } from "../run-action";
import "../uncertain-line.css";

type Connection = { id: string; label: string; credentialOwnerId: string; state: string; verified: boolean; challengeUrl: string };
function owningChallenge(value: Connection): string | undefined {
  try {
    const url = new URL(value.challengeUrl, window.location.origin);
    if (url.origin !== window.location.origin || url.pathname !== `/api/v1/outbound-connections/${value.id}/challenge` || url.search || url.hash || url.username || url.password) return;
    return url.href;
  } catch { return; }
}
export function ConnectionRequests({ conversationId, active, revision, onRevoked }: { conversationId?: string; active: boolean; revision: number; onRevoked: () => void }) {
  const [connections, setConnections] = useState<Connection[]>([]);
  // Shown only while no connection is listed; any other failure keeps the list. A refused read drops the list and says nothing:
  // the conversation itself says the person has no access, so a second refusal line here would repeat it.
  const [error, setError] = useState("");
  // The next read follows the person's revoke (onRevoked bumps the revision), so the person started it.
  const revoked = useRef(false);
  const shown = useRef(false);
  const [busy, setBusy] = useState<string>();
  const [revoking, setRevoking] = useState<string | null>(null);
  // A revoke whose outcome is not known, said at its row until the next revoke or a read issued after the outcome (`after`, a
  // count of reads issued) answers.
  const [uncertain, setUncertain] = useState<{ id: string; message: string; after: number } | null>(null);
  const reads = useRef(0);
  useEffect(() => {
    if (!active || !conversationId) return;
    const abort = new AbortController();
    const path = `/api/v1/conversations/${encodeURIComponent(conversationId)}/outbound-connections`;
    async function load() {
      const followsRevoke = revoked.current;
      try {
        const issued = ++reads.current;
        const value = await request<{ requests: Connection[] }>(path, { signal: abort.signal });
        if (!abort.signal.aborted) { revoked.current = false; const next = value.requests.filter(item => owningChallenge(item)); shown.current = next.length > 0; setConnections(next); setError(""); setUncertain(line => line && issued > line.after ? null : line); }
      } catch (cause) {
        if (abort.signal.aborted) return;
        revoked.current = false;
        const outcome = failedReadOutcome(cause, { shown: shown.current, started: followsRevoke });
        if (outcome === "refused") { shown.current = false; setConnections([]); setError(""); }
        else if (outcome === "toast") reloadWarning("connection requests", "outbound:reload", cause);
        else if (outcome === "in-place" && !isTransientError(cause)) setError(current => current || userMessage(cause));
      }
    }
    void load();
    return () => abort.abort();
  }, [conversationId, active, revision]);
  const revoke = async (connection: Connection) => {
    if (busy) return;
    setBusy(connection.id);
    setUncertain(null);
    // One operation per revoke until it is known to be done, so a repeat after an unknown outcome is the same revoke.
    const key = `studio:outbound:${connection.credentialOwnerId}:${connection.id}:revoke`;
    try {
      let operationId = sessionStorage.getItem(key);
      if (!operationId) { operationId = crypto.randomUUID(); sessionStorage.setItem(key, operationId); }
      const outcome = await runAction(() => post(`/api/v1/outbound-connections/${encodeURIComponent(connection.id)}/challenge`, { operationId, decision: "revoke" }),
        { toastId: "outbound:revoke", onUncertain: message => { setUncertain({ id: connection.id, message, after: reads.current }); setRevoking(null); } });
      if (outcome !== "ok") return;
      setConnections(values => values.filter(value => value.id !== connection.id)); setRevoking(null);
      sessionStorage.removeItem(key);
      revoked.current = true;
      onRevoked();
    } finally { setBusy(undefined); }
  };
  if (!connections.length && !error) return null;
  return <DividedList aria-label="Connection requests">
    {connections.map(connection => <DetailRow key={connection.id} icon={<Plug size={17} />} title={connection.label}
      actions={connection.verified ? <Button size="sm" disabled={!!busy} aria-expanded={revoking === connection.id} onClick={() => setRevoking(revoking === connection.id ? null : connection.id)}>Revoke</Button> : <Button size="sm" nativeButton={false} className="h-auto min-h-(--height-control) max-w-full py-1.5 text-left whitespace-normal wrap-anywhere @xl:max-w-72" render={<a href={owningChallenge(connection)} target="_blank" rel="noopener noreferrer" />}>Connect {connection.label}</Button>}
      panel={connection.verified && revoking === connection.id && <ConfirmInline label={`Revoke ${connection.label}`} message={`Revoke ${connection.label}? You cannot undo this.`} confirmLabel="Revoke" busy={busy === connection.id}
        onConfirm={() => void revoke(connection)} onCancel={() => setRevoking(null)} />}>
      {uncertain?.id === connection.id && <p className="uncertain-line" role="alert">{uncertain.message}</p>}
    </DetailRow>)}
    {!connections.length && error && <li><p role="alert">{error}</p></li>}
  </DividedList>;
}
