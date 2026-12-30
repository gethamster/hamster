import { useQuery } from "@tanstack/react-query";
import { askAdministrator, failureParts, namedConnection, namedModel, offersSettings, onFailedThread } from "../agent-delivery.mjs";
import { request } from "../api";

/** The key a model server refused: the provider it was for, and when the turn failed. */
export type RefusedKey = { provider: string; at?: string };
type ModelHint = { name: string | null; settings: string; askAdministrator?: boolean; refusedKey?: { reason: string; next: string } | null };

/** A turn the agent accepted and then could not finish: one muted line after the last message, in
 * the conversation, until the next turn starts. The composer stays free; it is the retry. A step
 * the sentence names in Settings is a link there. A rate limit names its `model` (the turn's model
 * reference) as Settings shows it, and its link opens the model choice the person can change:
 * the instance's for an administrator, their own for anyone else. Where their own choice does not
 * serve this conversation, a line that says a larger context helps asks an administrator instead.
 * On a thread that failed (`threadFailed`) no message starts a turn, so the line names the retry.
 * A refused key (`refusedKey`) is named by its connection, with the page where it can be replaced.
 * Until Studio answers, or when it cannot, the line keeps the model's id and the person's own
 * choice. */
export function FailedTurn({ message, model, refusedKey, conversationId, threadFailed }: { message: string; model?: string; refusedKey?: RefusedKey; conversationId?: string | null; threadFailed?: boolean }) {
  const params = new URLSearchParams();
  if (model) params.set("model", model);
  if (conversationId) params.set("conversation", conversationId);
  if (refusedKey) params.set("refused", refusedKey.provider);
  if (refusedKey?.at) params.set("at", refusedKey.at);
  const query = params.toString();
  const hint = useQuery({
    queryKey: ["rate-limit-hint", query],
    queryFn: () => request<ModelHint>(`/api/v1/models/rate-limit-hint${query ? `?${query}` : ""}`),
    enabled: offersSettings(message) || Boolean(message && refusedKey && conversationId),
    staleTime: 5 * 60_000,
    retry: false,
  });
  if (!message) return null;
  const named = model ? namedModel(message, model, hint.data?.name) : message;
  const reachable = hint.data?.askAdministrator ? askAdministrator(named) : named;
  const said = refusedKey ? namedConnection(reachable, hint.data?.refusedKey) : reachable;
  const sentence = threadFailed ? onFailedThread(said) : said;
  const settings = hint.data?.settings?.startsWith("#settings/") ? hint.data.settings : undefined;
  return (
    <p className="failed-turn mt-2 mb-3 text-xs text-muted-foreground" role="alert">
      {failureParts(sentence, settings).map((part, index) => part.href
        ? <a key={index} href={part.href} className="underline underline-offset-4 hover:text-foreground">{part.text}</a>
        : part.text)}
    </p>
  );
}
