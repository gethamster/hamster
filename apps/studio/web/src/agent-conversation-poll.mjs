import { singleFlight } from "./single-flight.mjs";
import { placeLateWords, unstoredWords } from "./late-words.mjs";

/** The pauses between the reads that look for a message Chief just took. The first read comes at
 * once; it may be too early, or skipped because another one is still on its way. */
const ARRIVAL_PAUSES_MS = [250, 500, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000];

/** How long an open stream may bring nothing, not even the blank line the agent sends every 10 s
 * while it is quiet, before the page lets it go. Two of those lines may be missing. */
const SILENT_STREAM_MS = 25_000;

/**
 * Coordinates snapshot reads, NDJSON streaming, incremental event append, and
 * visibility/streaming-aware 3 s fallback polling for an agent conversation.
 *
 * The 3 s interval pauses while an NDJSON stream is active (`stream`) or the
 * tab is hidden (`isHidden()`). Returning to a visible tab immediately polls
 * when not streaming, and a stream disconnect clears `stream` so polling
 * resumes as fallback. A stream can also stay open and bring nothing more: a
 * workspace that stopped does not end it, and a proxy may hide that it ended.
 * The page lets it go when Studio says that no agent can be followed, or when
 * it was silent for longer than `SILENT_STREAM_MS`, and then reads as after a
 * disconnect.
 *
 * On a thread, Studio says whether an agent can be followed now (`agent`): the first read
 * carries it, and `setAgent` passes on what the page's own repeated read says. While none can
 * (the workspace sleeps, starts or is lost), only Studio's copy can change, so the page reads
 * until it holds that copy (`storedThrough`) and then neither polls nor tries the stream. When
 * the workspace wakes, or more words are stored, it reads at once. A page that is told nothing
 * polls as above.
 *
 * A message may be answered in a new session, for example after the workspace slept. The page
 * learns that from a read, and an open stream on the old session would hold the next one back:
 * whoever sends a message calls `expectMessage` before, and what it returns once Chief took the
 * message, and the page then reads until it follows the session that has it. The old stream
 * stays open beside the new one until the server ends it, and its last words go before the new
 * session's.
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
  now = () => Date.now(),
  pause = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); }),
}) {
  let disposed = false;
  /** The stream the page follows: its session, how to close it, and when it last brought anything. */
  let stream = null;
  /** Streams of sessions the page left for a newer one, until they end: `after` is the key of the
   * last event the page has of that session. */
  let leaving = [];
  /** What came on them, or was not stored when the page left them (`late-words.mjs`). */
  let late = [];
  /** The session Studio last named. */
  let namedSession = "";
  let events = [];
  let eventKeys = new Set();
  let older = [];
  let currentMessages = [];
  let currentSession = "";
  let streamCursor = null;
  let read = false;
  /** What the page's repeated read last said; undefined while it says nothing. */
  let agent;
  /** How far Studio's copy went at the last read. */
  let readThrough;
  const controller = new AbortController();

  const resting = () => agent?.live === false;
  /** Nothing can answer a read with something new. */
  const settled = () => read && resting() && !storedAfter(agent.storedThrough, readThrough);

  const silent = (open) => now() - open.heardAt > SILENT_STREAM_MS;

  const dropStream = () => {
    const dropped = stream;
    stream = null;
    dropped?.controller.abort();
  };

  const dropLeaving = (which = () => true) => {
    const dropped = leaving.filter(which);
    leaving = leaving.filter((open) => !dropped.includes(open));
    for (const open of dropped) open.controller.abort();
  };

  /** Whether the page still hears from its stream. One that went silent is let go. */
  const following = () => {
    dropLeaving(silent);
    if (stream && silent(stream)) dropStream();
    return stream !== null;
  };

  const setAgent = (next) => {
    if (disposed) return;
    const slept = resting();
    agent = next;
    if (resting()) {
      dropStream();
      dropLeaving();
    }
    if (stream || !read || settled()) return;
    if (slept ? next : resting()) void load();
  };

  const onVisibilityChange = () => {
    if (disposed || isHidden() || following() || settled()) return;
    void load();
  };

  const stop = () => {
    if (disposed) return;
    disposed = true;
    controller.abort();
    dropStream();
    dropLeaving();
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
      if (failure) onFailedTurn(typeof failureSentence === "function" ? failureSentence(failure) : stoppedTurn, failure.code || "", failure.refusedKey);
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

  /** Studio named a newer session, and `incoming` is what it holds. */
  const leaveSession = (incoming) => {
    const kept = new Set(late.map(({ event }) => eventKey(event)));
    late = [...late, ...unstoredWords(events, incoming, eventKey).filter(({ event }) => !kept.has(eventKey(event)))];
    if (!stream) return;
    leaving = [...leaving, stream];
    stream.after = events.length > 0 ? eventKey(events.at(-1)) : undefined;
    stream = null;
  };

  /** A word of a session the page left: it goes before the newer session's. */
  const takeLateWord = (from, event) => {
    const key = eventKey(event);
    if (!eventKeys.has(key)) {
      late = [...late, { event, after: from.after }];
      events = placeLateWords(events, late, eventKey);
      eventKeys.add(key);
      publish(false);
    }
    from.after = key;
  };

  const mergeHistory = (incoming) => {
    if (late.length === 0) return mergeAgentHistory(events, incoming);
    const stored = new Set(incoming.map(eventKey));
    late = late.filter(({ event }) => !stored.has(eventKey(event)));
    const apart = new Set(late.map(({ event }) => eventKey(event)));
    const own = events.filter((event) => !apart.has(eventKey(event)));
    const merged = placeLateWords(mergeAgentHistory(own, incoming), late, eventKey);
    const same = merged.length === events.length && merged.every((event, index) => eventKey(event) === eventKey(events[index]));
    return same ? events : merged;
  };

  const follow = (sessionId) => {
    const opened = { sessionId, controller: new AbortController(), heardAt: now(), after: undefined };
    stream = opened;
    let nextIndex = agentStreamStart(streamCursor, sessionId);
    const query = new URLSearchParams({ startIndex: String(nextIndex), sessionId });
    void consumeNdjson(`/api/v1/conversations/${id}/stream?${query}`, (event) => {
      if (event.$eve) return;
      if (leaving.includes(opened)) {
        takeLateWord(opened, event);
        return;
      }
      // Words of a stream that was let go come again on the one that replaced it.
      if (stream !== opened) return;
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
    }, opened.controller.signal, () => { opened.heardAt = now(); })
      .catch((cause) => { if (stream === opened) failed(cause); })
      .finally(() => {
        if (stream === opened) stream = null;
        leaving = leaving.filter((open) => open !== opened);
      });
  };

  const load = singleFlight(async () => {
    if (disposed) return;
    try {
      const conversation = await request(`/api/v1/conversations/${id}`, { signal: controller.signal });
      if (disposed) return;
      readThrough = conversation.agent?.storedThrough;
      const incoming = conversation.events || [];
      const snapshotCursor = conversation.streamCursor;
      if (snapshotCursor && (streamCursor?.sessionId !== snapshotCursor.sessionId || snapshotCursor.nextIndex > streamCursor.nextIndex)) {
        streamCursor = snapshotCursor;
      }
      if (older.length === 0 && conversation.before) onBefore(conversation.before);
      const named = conversation.agentSessionId;
      if (named && namedSession && named !== namedSession) leaveSession(incoming);
      if (named) namedSession = named;
      // The first read always publishes, so it replaces the kept copy even when it holds no events.
      const merged = mergeHistory(incoming);
      if (merged !== events || !read) {
        events = merged;
        eventKeys = new Set(events.map(eventKey));
        read = true;
        onLoaded(true);
        publish(true);
      }
      // The repeated read is newer than this answer, once it has said something.
      const live = (agent ?? conversation.agent)?.live !== false;
      if (named && live && !stream) follow(named);
    } catch (cause) {
      failed(cause);
    }
  });

  /** Looks for a message on its way to Chief. Call the result once Chief took it: the page reads
   * at once, and again after short pauses, until it holds a message that is new since now or
   * follows another session than now. A stream that already brought the message needs no read. */
  const expectMessage = () => {
    const before = namedSession;
    const known = new Set(eventKeys);
    const received = (event) => event.type === "message.received" && !event.data?.kind && !known.has(eventKey(event));
    const arrived = () => (stream && stream.sessionId !== before) || events.some(received);
    const look = async () => {
      if (disposed || arrived()) return;
      // What the page's repeated read said about a sleeping workspace is older than this message.
      agent = undefined;
      await load();
      for (const ms of ARRIVAL_PAUSES_MS) {
        if (disposed || arrived()) return;
        await pause(ms);
        if (disposed || arrived()) return;
        await load();
      }
    };
    return () => { void look(); };
  };

  addVisibilityListener(onVisibilityChange);
  void load();
  const timer = setIntervalFn(() => {
    if (disposed || isHidden() || following() || settled()) return;
    void load();
  }, intervalMs);

  return { stop, loadOlder, setAgent, expectMessage };
}

/** Whether the stored position `next` (`<generation>.<index>`, null for none) lies after `last`. A
 * read that named no position may lack anything stored since.
 * @param {string | null | undefined} next
 * @param {string | null | undefined} last */
function storedAfter(next, last) {
  if (!next) return false;
  if (!last) return true;
  const [generation, index] = next.split(".").map(Number);
  const [lastGeneration, lastIndex] = last.split(".").map(Number);
  return generation > lastGeneration || (generation === lastGeneration && index > lastIndex);
}
