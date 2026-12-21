import { useEffect, useState, type ReactNode } from "react";
import { post, request } from "../api";
import { userMessage } from "../api-errors.mjs";
import { Button } from "./ui/button";

const LONG_LASTING = new Set([
  "team_model_out_of_credit",
  "team_model_key_invalid",
  "team_model_not_offered",
]);

type Offer = {
  askId: string;
  text: string;
  kind: "switch" | "no_key";
  choices: { id: string; label: string }[];
  tryAgain: string;
};

function linkedText(text: string): ReactNode[] {
  const parts: ReactNode[] = [];
  const pattern = /\[([^\]]+)\]\(([^)]+)\)/g;
  let last = 0;
  let match: RegExpExecArray | null;
  let key = 0;
  while ((match = pattern.exec(text))) {
    if (match.index > last) parts.push(text.slice(last, match.index));
    parts.push(
      <a key={key++} href={match[2]} className="underline underline-offset-4 hover:text-foreground">
        {match[1]}
      </a>,
    );
    last = match.index + match[0].length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return parts;
}

/** After a long-lasting team-model failure, let this person switch that one request onto an existing connection. */
export function ModelFallbackAsk({ conversationId, reason, reasonSentence, onRetry }: {
  conversationId?: string | null;
  reason?: string;
  reasonSentence?: string;
  onRetry?: () => void;
}) {
  const [offer, setOffer] = useState<Offer | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    setOffer(null);
    setError("");
    if (!conversationId || !reason || !LONG_LASTING.has(reason) || !reasonSentence) return;
    const query = new URLSearchParams({ reason, reasonSentence });
    let cancelled = false;
    void request<Offer | null>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback?${query}`)
      .then(value => { if (!cancelled) setOffer(value); })
      .catch(() => { if (!cancelled) setOffer(null); });
    return () => { cancelled = true; };
  }, [conversationId, reason, reasonSentence]);
  if (!offer) return null;
  const choose = async (connectionId: string) => {
    if (!conversationId) return;
    setBusy(true);
    setError("");
    try {
      await post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback/answer`, {
        askId: offer.askId,
        connectionId,
      });
      setOffer(null);
      onRetry?.();
    } catch (cause) {
      setError(userMessage(cause));
    } finally {
      setBusy(false);
    }
  };
  const retry = async () => {
    if (!conversationId) return;
    setBusy(true);
    setError("");
    try {
      await post(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback/retry`, {});
      setOffer(null);
      onRetry?.();
    } catch (cause) {
      setError(userMessage(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-2 mb-3 grid gap-2">
      <p className="m-0 whitespace-pre-wrap text-sm text-foreground">{linkedText(offer.text)}</p>
      <div className="flex flex-wrap gap-2">
        {offer.kind === "switch" && offer.choices.map(choice => (
          <Button key={choice.id} type="button" size="sm" disabled={busy} onClick={() => void choose(choice.id)}>
            {choice.label}
          </Button>
        ))}
        <Button type="button" size="sm" variant="secondary" disabled={busy} onClick={() => void retry()}>
          {offer.tryAgain || "Try again"}
        </Button>
      </div>
      {error && <p role="alert" className="m-0 text-sm text-destructive">{error}</p>}
    </div>
  );
}
