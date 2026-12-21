import { singleFlight } from "./single-flight.mjs";

/**
 * Coordinates snapshot reads, NDJSON streaming, incremental event append, and
 * visibility/streaming-aware 3 s fallback polling for an agent conversation.
 *
 * The 3 s interval pauses while an NDJSON stream is active (`streaming`) or the
 * tab is hidden (`isHidden()`). Returning to a visible tab immediately polls
 * when not streaming, and a stream disconnect clears `streaming` so polling
 * resumes as fallback.
 */
export function startAgentConversation({
  id,
  request,
  consumeNdjson,
  mergeAgentHistory,
  agentMessages,
  eventKey,
  agentStreamStart,
  agentFailureReason,
  latestTurnFailure,
  failureSentence,
  stoppedTurn,
  isAccessRefusal,
  userMessage,
  onMessages,
  onLoaded,
  onBefore,
  onFailedTurn,
  onRefusal,
  onForgetCache,
  intervalMs = 3000,
  isHidden = () => typeof document !== "undefined" && document.hidden,
  addVisibilityListener = (listener) => {
    if (typeof document !== "undefined") document.addEventListener("visibilitychange", listener);
  },
  removeVisibilityListener = (listener) => {
    if (typeof document !== "undefined") document.removeEventListener("visibilitychange", listener);
  },
  setIntervalFn = (fn, ms) => window.setInterval(fn, ms),
  clearIntervalFn = (handle) => window.clearInterval(handle),
}) {
  let disposed = false;
  let streaming = false;
  let events = [];
  let eventKeys = new Set();
  let older = [];
  let currentMessages = [];
  let currentSession = "";
  let streamCursor = null;
  let read = false;
  const controller = new AbortController();

  const onVisibilityChange = () => {
    if (disposed || isHidden() || streaming) return;
    void load();
  };

  const stop = () => {
    if (disposed) return;
    disposed = true;
    controller.abort();
    clearIntervalFn(timer);
    removeVisibilityListener(onVisibilityChange);
  };

  const failed = (cause) => {
    if (disposed || !isAccessRefusal(cause)) return;
    stop();
    onForgetCache?.();
    currentMessages = [];
    onMessages([], false);
    onLoaded(true);
    onFailedTurn("", "");
    onRefusal(userMessage(cause));
  };

  const publish = (keep = false) => {
    const combined = [...older.filter((event) => !eventKeys.has(eventKey(event))), ...events];
    let session = "";
    let generation = 0;
    const seen = new Set();
    for (const event of combined) {
      if (event.$eve) continue;
      if (event.meta?.id) {
        if (seen.has(event.meta.id)) continue;
        seen.add(event.meta.id);
      }
      if (event.type === "session.started") session = event.data?.sessionId || `generation:${++generation}`;
    }
    currentSession = session;
    currentMessages = agentMessages(combined);
    onMessages(currentMessages, keep);
    if (typeof latestTurnFailure === "function") {
      const failure = latestTurnFailure(combined);
      if (failure) onFailedTurn(typeof failureSentence === "function" ? failureSentence(failure) : stoppedTurn, failure.code || "");
      else onFailedTurn("", "");
    }
  };

  const publishStreamEvent = (event) => {
    if (event.type === "message.appended") {
      const delta = event.data?.messageDelta;
      if (typeof delta === "string" && delta.length > 0) {
        const assistantId = `${currentSession}:${event.data?.turnId}:assistant:${event.data?.stepIndex ?? 0}`;
        const last = currentMessages.at(-1);
        if (last && last.id === assistantId) {
          const updated = { ...last, text: `${last.text}${delta}`, at: last.at ?? event.meta?.at };
          currentMessages = [...currentMessages.slice(0, -1), updated];
          onMessages(currentMessages, false);
          return;
        }
      }
    }
    publish(false);
  };

  const loadOlder = async (beforeCursor) => {
    if (!beforeCursor || disposed) return;
    const page = await request(`/api/v1/conversations/${id}?before=${encodeURIComponent(beforeCursor)}`, { signal: controller.signal });
    if (disposed) return;
    older = mergeAgentHistory(older, page.events || []);
    onBefore(page.before || "");
    publish(false);
  };

  const load = singleFlight(async () => {
    if (disposed) return;
    try {
      const conversation = await request(`/api/v1/conversations/${id}`, { signal: controller.signal });
      if (disposed) return;
      const incoming = conversation.events || [];
      const snapshotCursor = conversation.streamCursor;
      if (snapshotCursor && (streamCursor?.sessionId !== snapshotCursor.sessionId || snapshotCursor.nextIndex > streamCursor.nextIndex)) {
        streamCursor = snapshotCursor;
      }
      if (older.length === 0 && conversation.before) onBefore(conversation.before);
      // The first read always publishes, so it replaces the kept copy even when it holds no events.
      const merged = mergeAgentHistory(events, incoming);
      if (merged !== events || !read) {
        events = merged;
        eventKeys = new Set(events.map(eventKey));
        read = true;
        onLoaded(true);
        publish(true);
      }
      if (conversation.agentSessionId && !streaming) {
        streaming = true;
        const sessionId = conversation.agentSessionId;
        let nextIndex = agentStreamStart(streamCursor, sessionId);
        const query = new URLSearchParams({ startIndex: String(nextIndex), sessionId });
        void consumeNdjson(`/api/v1/conversations/${id}/stream?${query}`, (event) => {
          if (disposed || event.$eve) return;
          nextIndex++;
          if (!streamCursor || streamCursor.sessionId !== sessionId || nextIndex > streamCursor.nextIndex) {
            streamCursor = { sessionId, nextIndex };
          }
          const key = eventKey(event);
          if (!eventKeys.has(key)) {
            eventKeys.add(key);
            events.push(event);
            publishStreamEvent(event);
          }
          if (["turn.failed", "session.failed"].includes(event.type) && typeof latestTurnFailure !== "function") {
            onFailedTurn(agentFailureReason(event) ?? stoppedTurn, "");
          } else if (event.type === "turn.started" && typeof latestTurnFailure !== "function") {
            onFailedTurn("", "");
          }
        }, controller.signal).catch(failed).finally(() => { streaming = false; });
      }
    } catch (cause) {
      failed(cause);
    }
  });

  addVisibilityListener(onVisibilityChange);
  void load();
  const timer = setIntervalFn(() => {
    if (disposed || streaming || isHidden()) return;
    void load();
  }, intervalMs);

  return { stop, loadOlder };
}
