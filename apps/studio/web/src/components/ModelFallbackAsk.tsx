import { useEffect, useState, type ReactNode } from "react";
import { post, request } from "../api";
import { userMessage } from "../api-errors.mjs";
import { Button } from "./ui/button";

const LONG_LASTING = new Set([
  "installation_model_billing",
  "installation_billing_ended",
  "team_model_out_of_credit",
  "team_model_key_invalid",
  "team_model_not_offered",
  "personal_model_out_of_credit",
  "personal_model_key_invalid",
  "personal_model_not_offered",
]);

const MODELS = "#settings/instance-inference?tab=models";
/** The account site's Billing page or this instance's page, the only links outside Settings. */
const ACCOUNT_SITE = /^https?:\/\/[^\s?#]+\/(billing|accounts|tenants\/[^\s/?#]+\/settings)$/;
const PERSONAL = new Set([
  "#settings/personal-inference?tab=connections",
  "#settings/personal-inference?tab=models",
]);

type Offer = {
  text: string;
  admin: boolean;
  /** Null where the conversation takes no resend, or someone else wrote the message. */
  tryAgain: string | null;
  /** The failure Try again belongs to. */
  failure?: string | null;
};

/** What a retry sent: the turn's session and the text sent again. */
export type RetryReceipt = { agentSessionId?: string; text?: string };

function settingsHref(url: string, admin: boolean): string | undefined {
  if (admin && ACCOUNT_SITE.test(url)) return url;
  const hash = url.includes("#") ? url.slice(url.indexOf("#")) : url;
  return PERSONAL.has(hash) || (admin && hash === MODELS) ? hash : undefined;
}

function linkedText(text: string, admin: boolean): ReactNode[] {
  const parts: ReactNode[] = [];
  const pattern = /\[([^\]]+)\]\(([^)]+)\)/g;
  let last = 0;
  let match: RegExpExecArray | null;
  let key = 0;
  while ((match = pattern.exec(text))) {
    if (match.index > last) parts.push(text.slice(last, match.index));
    const href = settingsHref(match[2], admin);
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

/** After a long-lasting model failure, show this viewer's recovery and Try again. */
export function ModelFallbackAsk({ conversationId, reason, reasonSentence, onRetry }: {
  conversationId?: string | null;
  reason?: string;
  reasonSentence?: string;
  onRetry?: (receipt: RetryReceipt) => void;
}) {
  const [offer, setOffer] = useState<Offer | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    setOffer(null);
    setError("");
    if (!conversationId || !reason || !LONG_LASTING.has(reason) || !reasonSentence) return;
    let cancelled = false;
    const load = () => request<Offer | null>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback`);
    void load()
      .then(async value => {
        if (!cancelled) setOffer(value);
        // The page can hear of the failure before it is stored, or before the admins are told.
        if (value && !value.text.startsWith("Ask ")) return;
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
      const receipt = await post<RetryReceipt>(`/api/v1/conversations/${encodeURIComponent(conversationId)}/model-fallback/retry`, { failure: offer.failure });
      setOffer(null);
      onRetry?.(receipt);
    } catch (cause) {
      setError(userMessage(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-2 mb-3 grid gap-2">
      <p className="m-0 whitespace-pre-wrap text-sm text-foreground">{linkedText(offer.text, offer.admin)}</p>
      {offer.tryAgain && <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" variant="secondary" disabled={busy} onClick={() => void retry()}>
          {offer.tryAgain}
        </Button>
      </div>}
      {error && <p role="alert" className="m-0 text-sm text-destructive">{error}</p>}
    </div>
  );
}
