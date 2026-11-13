import { useEffect, useRef, useState } from "react";
import { Plug } from "lucide-react";
import { isTransientError, post, request } from "../api";
import { DetailRow } from "../components/DetailRow";
import { ConfirmInline } from "../components/ConfirmInline";
import { DividedList } from "../components/DividedList";
import { Button } from "../components/ui/button";
import { failedReadOutcome, userMessage } from "../api-errors.mjs";
import { toast } from "../components/ui/sonner";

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
  // Shown only while no connection is listed: a refused read drops the list, any other failure keeps it. A refusal stays until a good read.
  const [loadError, setLoadError] = useState("");
  const [refusal, setRefusal] = useState("");
  // The next read follows the person's revoke (onRevoked bumps the revision), so the person started it.
  const revoked = useRef(false);
  const shown = useRef(false);
  useEffect(() => { shown.current = connections.length > 0; }, [connections]);
  const [busy, setBusy] = useState<string>();
  const [revoking, setRevoking] = useState<string | null>(null);
  useEffect(() => {
    if (!active || !conversationId) return;
    const abort = new AbortController();
    const path = `/api/v1/conversations/${encodeURIComponent(conversationId)}/outbound-connections`;
    async function load() {
      const followsRevoke = revoked.current;
      try {
        const value = await request<{ requests: Connection[] }>(path, { signal: abort.signal });
        if (!abort.signal.aborted) { revoked.current = false; setConnections(value.requests.filter(item => owningChallenge(item))); setLoadError(""); setRefusal(""); }
      } catch (cause) {
        if (abort.signal.aborted) return;
        revoked.current = false;
        const outcome = failedReadOutcome(cause, { shown: shown.current, started: followsRevoke });
        if (outcome === "refused") { setConnections([]); setRefusal(userMessage(cause)); }
        else if (outcome === "toast") toast.warning(userMessage(cause), { id: "outbound:reload" });
        else if (outcome === "in-place" && !isTransientError(cause)) setLoadError(userMessage(cause));
      }
    }
    void load();
    return () => abort.abort();
  }, [conversationId, active, revision]);
  const revoke = async (connection: Connection) => {
    if (busy) return;
    setBusy(connection.id); setLoadError("");
    const key = `studio:outbound:${connection.credentialOwnerId}:${connection.id}:revoke`;
    try {
      let operationId = sessionStorage.getItem(key);
      if (!operationId) { operationId = crypto.randomUUID(); sessionStorage.setItem(key, operationId); }
      await post(`/api/v1/outbound-connections/${encodeURIComponent(connection.id)}/challenge`, { operationId, decision: "revoke" });
      setConnections(values => values.filter(value => value.id !== connection.id)); setRevoking(null);
      sessionStorage.removeItem(key);
      revoked.current = true;
      onRevoked();
    } catch (cause) { toast.error(userMessage(cause), { id: "outbound:revoke" }); }
    finally { setBusy(undefined); }
  };
  if (!connections.length && !refusal && !loadError) return null;
  return <DividedList aria-label="Connection requests">
    {connections.map(connection => <DetailRow key={connection.id} icon={<Plug size={17} />} title={connection.label}
      actions={connection.verified ? <Button size="sm" disabled={!!busy} aria-expanded={revoking === connection.id} onClick={() => setRevoking(revoking === connection.id ? null : connection.id)}>Revoke</Button> : <Button size="sm" nativeButton={false} render={<a href={owningChallenge(connection)} target="_blank" rel="noopener noreferrer" />}>Connect {connection.label}</Button>}
      panel={connection.verified && revoking === connection.id && <ConfirmInline label={`Revoke ${connection.label}`} message={`Revoke ${connection.label}? You cannot undo this.`} confirmLabel="Revoke" busy={busy === connection.id}
        onConfirm={() => void revoke(connection)} onCancel={() => setRevoking(null)} />} />)}
    {!connections.length && (refusal || loadError) && <li><p role="alert">{refusal || loadError}</p></li>}
  </DividedList>;
}
