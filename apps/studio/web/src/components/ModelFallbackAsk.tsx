import { useEffect, useState, type ReactNode } from "react";
import { post, request } from "../api";
import { userMessage } from "../api-errors.mjs";
import { Button } from "./ui/button";

const LONG_LASTING = new Set([
  "team_model_out_of_credit",
  "team_model_key_invalid",
  "team_model_not_offered",
]);

const MODELS = "#settings/instance-inference?tab=models";

type Offer = {
  text: string;
  admin: boolean;
  tryAgain: string;
};

function settingsHref(url: string): string | undefined {
  const hash = url.includes("#") ? url.slice(url.indexOf("#")) : url;
  return hash === MODELS ? hash : undefined;
}

function linkedText(text: string, admin: boolean): ReactNode[] {
  const parts: ReactNode[] = [];
  const pattern = /\[([^\]]+)\]\(([^)]+)\)/g;
  let last = 0;
  let match: RegExpExecArray | null;
  let key = 0;
  while ((match = pattern.exec(text))) {
    if (match.index > last) parts.push(text.slice(last, match.index));
    const href = admin ? settingsHref(match[2]) : undefined;
    if (href) {
      parts.push(
        <a key={key++} href={href} className="underline underline-offset-4 hover:text-foreground">
          {match[1]}
        </a>,
      );
    } else {
      parts.push(match[1]);
    }
    last = match.index + match[0].length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return parts;
}

/** After a long-lasting team-model failure, show this viewer's recovery and Try again. */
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
    const query = new URLSearchParams({ reason });
    let cancelled = false;
    const load = () => request<Offer | null>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback?${query}`);
    void load()
      .then(async value => {
        if (!cancelled) setOffer(value);
        if (!value?.text.startsWith("Ask ")) return;
        await new Promise(resolve => setTimeout(resolve, 1500));
        if (cancelled) return;
        const again = await load();
        if (!cancelled) setOffer(again);
      })
      .catch(() => { if (!cancelled) setOffer(null); });
    return () => { cancelled = true; };
  }, [conversationId, reason, reasonSentence]);
  if (!offer) return null;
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
      <p className="m-0 whitespace-pre-wrap text-sm text-foreground">{linkedText(offer.text, offer.admin)}</p>
      <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" variant="secondary" disabled={busy} onClick={() => void retry()}>
          {offer.tryAgain || "Try again"}
        </Button>
      </div>
      {error && <p role="alert" className="m-0 text-sm text-destructive">{error}</p>}
    </div>
  );
}
