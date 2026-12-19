import { useQuery } from "@tanstack/react-query";
import { failureParts, namedModel, SETTINGS_LINK_TEXT } from "../agent-delivery.mjs";
import { request } from "../api";

type RateLimitHint = { name: string | null; settings: string };

/** A turn the agent accepted and then could not finish: one muted line after the last message, in
 * the conversation, until the next turn starts. The composer stays free; it is the retry. A step
 * the sentence names in Settings is a link there. A rate limit names its `model` (the turn's model
 * reference) as Settings shows it, and its link opens the model choice the person can change:
 * the instance's for an administrator, their own for anyone else. Until Studio answers, or when
 * it cannot, the line keeps the model's id and the person's own choice. */
export function FailedTurn({ message, model }: { message: string; model?: string }) {
  const offersSettings = message.includes(SETTINGS_LINK_TEXT);
  const hint = useQuery({
    queryKey: ["rate-limit-hint", model ?? ""],
    queryFn: () => request<RateLimitHint>(
      `/api/v1/models/rate-limit-hint${model ? `?model=${encodeURIComponent(model)}` : ""}`,
    ),
    enabled: offersSettings,
    staleTime: 5 * 60_000,
    retry: false,
  });
  if (!message) return null;
  const sentence = model ? namedModel(message, model, hint.data?.name) : message;
  const settings = hint.data?.settings?.startsWith("#settings/") ? hint.data.settings : undefined;
  return (
    <p className="failed-turn mt-2 mb-3 text-xs text-muted-foreground" role="alert">
      {failureParts(sentence, settings).map((part, index) => part.href
        ? <a key={index} href={part.href} className="underline underline-offset-4 hover:text-foreground">{part.text}</a>
        : part.text)}
    </p>
  );
}
