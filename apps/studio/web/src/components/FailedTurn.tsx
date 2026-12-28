import { useQuery } from "@tanstack/react-query";
import { askAdministrator, failureParts, namedModel, offersSettings } from "../agent-delivery.mjs";
import { request } from "../api";

type ModelHint = { name: string | null; settings: string; askAdministrator?: boolean };

/** A turn the agent accepted and then could not finish: one muted line after the last message, in
 * the conversation, until the next turn starts. The composer stays free; it is the retry. A step
 * the sentence names in Settings is a link there. A rate limit names its `model` (the turn's model
 * reference) as Settings shows it, and its link opens the model choice the person can change:
 * the instance's for an administrator, their own for anyone else. Where their own choice does not
 * serve this conversation, a line that says a larger context helps asks an administrator instead.
 * Until Studio answers, or when it cannot, the line keeps the model's id and the person's own
 * choice. */
export function FailedTurn({ message, model, conversationId }: { message: string; model?: string; conversationId?: string | null }) {
  const params = new URLSearchParams();
  if (model) params.set("model", model);
  if (conversationId) params.set("conversation", conversationId);
  const query = params.toString();
  const hint = useQuery({
    queryKey: ["rate-limit-hint", query],
    queryFn: () => request<ModelHint>(`/api/v1/models/rate-limit-hint${query ? `?${query}` : ""}`),
    enabled: offersSettings(message),
    staleTime: 5 * 60_000,
    retry: false,
  });
  if (!message) return null;
  const named = model ? namedModel(message, model, hint.data?.name) : message;
  const sentence = hint.data?.askAdministrator ? askAdministrator(named) : named;
  const settings = hint.data?.settings?.startsWith("#settings/") ? hint.data.settings : undefined;
  return (
    <p className="failed-turn mt-2 mb-3 text-xs text-muted-foreground" role="alert">
      {failureParts(sentence, settings).map((part, index) => part.href
        ? <a key={index} href={part.href} className="underline underline-offset-4 hover:text-foreground">{part.text}</a>
        : part.text)}
    </p>
  );
}
