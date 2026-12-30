// The attribute is required: this module also runs under `node:test`, where Node imports JSON
// only with `type: "json"`; the bundler accepts it as well.
import refusals from "./model-refusals.json" with { type: "json" };
import turnFailures from "./turn-failures.json" with { type: "json" };
import { settingsParts } from "./markdown.mjs";

/** Studio's sentence for each model refusal a person can act on, by its code. Studio's tests
 * check that it matches Studio's own refusals and the agent's allow-list. */
const MODEL_REFUSALS = Object.freeze({ ...refusals.sentences });

/** Every sentence of Studio's own, today's and an earlier Studio's. An agent from before
 * agent-harness level 2 sends Studio's sentence as a failed turn's `message` without a code,
 * so a `message` that is exactly one of these is shown; no other `message` ever is. */
const STUDIO_SENTENCES = new Set([...Object.values(MODEL_REFUSALS), ...refusals.earlierSentences]);

const MODEL_FAILURES = ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"];
/** The model access code the sandbox gateway answers an expired credential with. */
const MODEL_ACCESS_UNAVAILABLE = "credential_unavailable";
const READER_SENTENCES = Object.freeze({ ...turnFailures.failures });
const UNKNOWN = Object.freeze({ ...turnFailures.unknown });
const CODE = /^[a-z0-9_]{1,64}$/;
const TOKEN = /^[A-Za-z0-9._:-]{1,80}$/;

/** A refusal Studio typed for the person: its code and sentence, or (from an earlier agent) a
 * `message` that is exactly one of Studio's sentences; otherwise `undefined`. The agent writes
 * the event, so any other text it carries, a provider's included, is never read. */
function refusal(data) {
  if (!MODEL_FAILURES.includes(data?.code)) return undefined;
  const reason = data?.details?.personFacingReason;
  if (typeof reason === "string" && Object.hasOwn(MODEL_REFUSALS, reason))
    return { code: reason, reason: MODEL_REFUSALS[reason], next: "", retryable: refusals.retryable[reason] === true };
  if (data?.message === MODEL_ACCESS_UNAVAILABLE)
    return { code: MODEL_ACCESS_UNAVAILABLE, ...READER_SENTENCES[MODEL_ACCESS_UNAVAILABLE], retryable: true };
  const known = Object.keys(MODEL_REFUSALS).find((code) => MODEL_REFUSALS[code] === data?.message);
  if (known) return { code: known, reason: data.message, next: "", retryable: refusals.retryable[known] === true };
  if (STUDIO_SENTENCES.has(data?.message))
    return { code: "model_access_refused", reason: data.message, next: "", retryable: false };
  return undefined;
}

/** An envelope sentence passed on as written: one plain, bounded line. */
function plain(value) {
  const text = typeof value === "string" ? value.trim() : "";
  return text && text.length <= 300 && !/[\n\r<>]/.test(text) ? text : undefined;
}

/** The harness's typed failure (ADR 0014): Studio's sentences for a code it knows, the
 * envelope's own fixed sentences for a code it does not know yet. */
function envelope(failure) {
  const code = typeof failure?.code === "string" && CODE.test(failure.code) ? failure.code : undefined;
  if (!code) return undefined;
  const known = READER_SENTENCES[code];
  return {
    code,
    reason: known?.reason ?? plain(failure.reason) ?? UNKNOWN.reason,
    next: known?.next ?? plain(failure.next) ?? UNKNOWN.next,
    retryable: code !== "session_effect_outcome_unknown" && failure.retryable === true,
  };
}

/** A failed turn with no envelope: its harness code in lower case. */
function uncoded(data) {
  const lower = typeof data?.code === "string" ? data.code.toLowerCase() : "";
  const code = CODE.test(lower) ? lower : UNKNOWN.code;
  const known = READER_SENTENCES[code] ?? UNKNOWN;
  return { code, reason: known.reason, next: known.next, retryable: code !== "session_effect_outcome_unknown" };
}

/** A failed turn as every reader shows it, the same as Studio's `TurnFailure`: a code, what
 * happened, the one next step, whether sending the message again can help, and the error id an
 * operator can find. `undefined` for any other event. */
export function turnFailure(event) {
  if (!["turn.failed", "session.failed"].includes(event?.type)) return undefined;
  const data = event.data;
  const failure = refusal(data) ?? envelope(data?.failure) ?? uncoded(data);
  const id = [data?.details?.errorId, event.meta?.id].find(value => typeof value === "string" && TOKEN.test(value));
  return { ...failure, errorId: id ?? null };
}

/** What happened and what to do, then the error id a person can pass on to an operator: the
 * same line MCP and Slack give for the turn. */
export function failureSentence(failure) {
  const sentence = failure.next ? `${failure.reason} ${failure.next}` : failure.reason;
  return failure.errorId ? `${sentence} (Error ${failure.errorId})` : sentence;
}

/** The sentence for a failed turn's event; `undefined` for any other event. */
export function agentFailureReason(event) {
  const failure = turnFailure(event);
  return failure && failureSentence(failure);
}

/** Surface only this viewer's rejected delivery, using a safe owner reason. */
export function agentDeliveryError(events, actorId) {
  if (!actorId) return "";
  for (const event of [...events].reverse()) {
    if (event.type === "message.received" &&
        Array.isArray(event.meta?.deliveryIds) &&
        event.meta.deliveryIds.some(id => typeof id === "string" && id.startsWith(`${actorId}:`))) return "";
    if (event.type !== "delivery.rejected") continue;
    const data = event.data || {};
    if (data.reason === "actor_scope_conflict" &&
        Array.isArray(data.deliveryIds) &&
        data.deliveryIds.some(id => typeof id === "string" && id.startsWith(`${actorId}:`))) {
      return "Your message was not admitted while another actor’s turn was active. Wait for it to finish, then send again.";
    }
  }
  return "";
}

/** How a rate-limit sentence names the model when its reader has only the failed event. */
const SELECTED_MODEL = "the selected model";
const MODEL_ID = /^[A-Za-z0-9._:/@-]{1,120}$/;

/** A model reference without its outer router (`openrouter/particle-ai/particle-1` is
 * `particle-ai/particle-1`): the model id a reply shows under it. */
export function modelId(reference) {
  return reference.includes("/") ? reference.slice(reference.indexOf("/") + 1) : reference;
}

/** The model the failed turn last asked, as its `step.started` recorded it with its outer router.
 * The agent writes the event, so only a plain model reference is ever read. */
function turnModel(events, before, turnId) {
  for (let index = before - 1; index >= 0; index--) {
    const event = events[index];
    if (event?.type !== "step.started" || (turnId !== undefined && event.data?.turnId !== turnId)) continue;
    const reference = typeof event.data?.modelId === "string" ? event.data.modelId : "";
    const model = modelId(reference);
    return model && model !== "dynamic" && MODEL_ID.test(reference) ? reference : undefined;
  }
  return undefined;
}

/** The failures a refused key can have, by their code. */
const KEY_FAILURES = ["model_configuration_invalid", "model_call_rejected"];
/** How a model server's answer says that it does not know the key. */
const KEY_REFUSALS = ["invalid_api_key", "invalid api key", "incorrect api key"];

/** Whether the model server refused the key of the failed call, by the same rule as Studio's
 * `key_refused`: a 401 always, a 403 only when the server's answer names the key. The answer is
 * only read here, never shown. */
function keyRefused(data) {
  const details = data?.details;
  const status = details?.statusCode ?? data?.failure?.upstreamStatus;
  if (status !== 403) return status === 401;
  return details?.upstreamType === "authentication_error" ||
    [details?.upstreamMessage, details?.responseBodySnippet].some(answer => typeof answer === "string" &&
      KEY_REFUSALS.some(words => answer.toLowerCase().includes(words)));
}

/** A turn's failure, its rate limit naming the model the turn asked by its id; `model` is that
 * model's reference, for a reader that looks up its display name (`namedModel`). `refusedKey`
 * says that the model server refused the key: the provider it was for, and when, for a reader
 * that asks Studio for the connection (`namedConnection`). */
function failureOfTurn(events, index) {
  const failure = turnFailure(events[index]);
  if (KEY_FAILURES.includes(failure?.code) && keyRefused(events[index].data)) {
    const reference = turnModel(events, index, events[index].data?.turnId);
    if (!reference?.includes("/")) return failure;
    const at = events[index].meta?.at;
    return { ...failure, refusedKey: { provider: reference.slice(0, reference.indexOf("/")), ...(typeof at === "string" && { at }) } };
  }
  if (failure?.code !== "model_provider_rate_limited") return failure;
  const model = turnModel(events, index, events[index].data?.turnId);
  return model ? { ...failure, reason: failure.reason.replace(SELECTED_MODEL, modelId(model)), model } : failure;
}

/** `sentence` with the model's id replaced by `name`, the display name Settings shows for it,
 * without the provider's part (`Anthropic: Claude Sonnet 4.6` is `Claude Sonnet 4.6`). A name
 * that is not one short plain line leaves the id. */
export function namedModel(sentence, reference, name) {
  if (typeof name !== "string" || !reference) return sentence;
  const shown = (name.includes(": ") ? name.slice(name.indexOf(": ") + 2) : name).trim();
  if (!shown || [...shown].length > 80 || /[\u0000-\u001f\u007f<>`*_[\]]/.test(shown)) return sentence;
  return sentence.replace(modelId(reference), shown);
}

/** `sentence` with Studio's words for the refused key (`{ reason, next }`) in place of the
 * failure's own. The error id stays. Without an answer from Studio the sentence stays. */
export function namedConnection(sentence, answer) {
  if (typeof answer?.reason !== "string" || typeof answer.next !== "string") return sentence;
  const own = KEY_FAILURES.map(code => `${READER_SENTENCES[code].reason} ${READER_SENTENCES[code].next}`)
    .find(text => sentence.startsWith(text));
  return own ? `${answer.reason} ${answer.next}${sentence.slice(own.length)}` : sentence;
}

/** The words of a rate limit's sentence that link to the model choice in Settings. */
const SETTINGS_LINK_TEXT = "choose another model in Settings";
/** Every step that links to the model choice: its words in a sentence (`link`), and what a person
 * who cannot change the model reads in their place (`ask`). */
const SETTINGS_STEPS = [{ link: SETTINGS_LINK_TEXT, ask: "" },
  ...Object.values(READER_SENTENCES).flatMap(sentence => "settings" in sentence ? [sentence.settings] : [])];
const settingsStep = sentence => SETTINGS_STEPS.find(step => sentence.includes(step.link));

/** Whether the sentence names the model choice in Settings. */
export function offersSettings(sentence) {
  return Boolean(settingsStep(sentence));
}

/** The sentence for a person who cannot change the model: it names an administrator in place of
 * the Settings step. A rate limit has no such words and stays as it is. */
export function askAdministrator(sentence) {
  const step = settingsStep(sentence);
  return step?.ask ? sentence.replace(step.link, step.ask) : sentence;
}

/** The model choice a member's link opens; an administrator's opens the instance's (Studio
 * answers which with the model's name). */
export const PERSONAL_MODELS = "#settings/personal-inference?tab=models";

/** A failure sentence in parts, each a plain `text` or a link with its `href`: its Settings step
 * links to `href`, the person's model choice, and a Settings page another failure names links to
 * that page. */
export function failureParts(sentence, href = PERSONAL_MODELS) {
  const link = settingsStep(sentence)?.link;
  if (!link) return settingsParts(sentence);
  const at = sentence.indexOf(link);
  return [
    { text: sentence.slice(0, at) },
    { text: link, href },
    { text: sentence.slice(at + link.length) },
  ].filter(part => part.text);
}

/** The failure a list of events ends on: the last `turn.failed`, or the last `session.failed`
 * when the turn recorded none. A later turn boundary makes an earlier failure stale. */
export function latestTurnFailure(events) {
  let session;
  for (let index = events.length - 1; index >= 0; index--) {
    const event = events[index];
    if (["turn.started", "turn.completed", "turn.cancelled", "session.completed"].includes(event.type)) break;
    if (event.type === "turn.failed") return failureOfTurn(events, index);
    if (event.type === "session.failed") {
      const failure = turnFailure(event);
      if (failure?.code === "session_effect_outcome_unknown") return failure;
      session ??= event;
    }
  }
  return session && turnFailure(session);
}

/** Chief's authorized transcript reports terminal failures without exposing upstream details. */
export function agentResponseError(events) {
  const failure = latestTurnFailure(events);
  return failure ? failureSentence(failure) : "";
}
