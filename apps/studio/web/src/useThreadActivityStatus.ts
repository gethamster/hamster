import { useRef, useState } from "react";
import { ApiError, request } from "./api";
import { singleFlight } from "./single-flight.mjs";
import { useMountEffect } from "./hooks/useMountEffect";
import { readThreadActivity, THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";
import type { ThreadActivityReaderInput, ThreadActivityReaderState } from "./thread-activity.mjs";
import type { ThreadDetail, ThreadSummary } from "./thread-shapes";

type Observation = {
  thread: ThreadSummary | ThreadDetail;
  response: ThreadActivityReaderInput["response"];
  boundary: object;
};
export type ThreadActivityStatus = { animate: boolean; label: string };

/** One expiry clock; labels belong to each source, terminal facts to the execution. */
export function useThreadActivityStatus(routeKey: string, thread?: ThreadDetail, listKey = routeKey) {
  const [, render] = useState(0);
  const observations = useRef(new Map<string, Observation>());
  const listObservations = useRef(new Map<string, Observation>());
  const states = useRef(new Map<string, ThreadActivityReaderState>());
  const listStates = useRef(new Map<string, ThreadActivityReaderState>());
  const terminals = useRef(new Map<string, Map<string, NonNullable<ThreadActivityReaderInput["activity"]>>>());
  const boundary = useRef({ routeKey, freshSince: Date.now() });
  const listBoundary = useRef({ routeKey: listKey, freshSince: Date.now() });
  const expiry = useRef<number | undefined>(undefined);
  if (boundary.current.routeKey !== routeKey) boundary.current = { routeKey, freshSince: Date.now() };
  if (listBoundary.current.routeKey !== listKey) listBoundary.current = { routeKey: listKey, freshSince: Date.now() };
  useMountEffect(() => () => window.clearTimeout(expiry.current));
  function read(id: string, input: ThreadActivityReaderInput, sourceStates?: Map<string, ThreadActivityReaderState>): ThreadActivityStatus {
    const previous = sourceStates?.get(id);
    let terminalByExecution = previous?.terminalByExecution ?? {};
    // Share execution facts, but let the reader derive terminal labels for this source.
    for (const [key, activity] of terminals.current.get(id) ?? []) {
      if (terminalByExecution[key]?.observedAt >= Date.parse(activity.observedAt)) continue;
      terminalByExecution = readThreadActivity({
        ...input, activity, response: { receivedAt: input.now },
      }, { lastKnown: null, terminalByExecution }).state.terminalByExecution;
    }
    const result = readThreadActivity(input, {
      lastKnown: previous?.lastKnown ?? null,
      terminalByExecution,
    });
    if (input.activity && result.state.terminalByExecution !== terminalByExecution) {
      let facts = terminals.current.get(id);
      if (!facts) terminals.current.set(id, facts = new Map());
      for (const [key, terminal] of Object.entries(result.state.terminalByExecution)) {
        if (terminal !== terminalByExecution[key]) facts.set(key, input.activity);
      }
    }
    sourceStates?.set(id, result.state);
    return { animate: result.animate, label: result.label };
  }
  function scheduleExpiry() {
    window.clearTimeout(expiry.current);
    const now = Date.now();
    const deadlines = [...observations.current.values(), ...listObservations.current.values()]
      .filter(observation => observation.response.receivedAt !== null && !observation.response.failed)
      .map(observation => observation.response.receivedAt! + THREAD_ACTIVITY_FRESHNESS_MS)
      .filter(deadline => deadline > now);
    if (deadlines.length) expiry.current = window.setTimeout(() => {
      render(value => value + 1);
      scheduleExpiry();
    }, Math.min(...deadlines) - now);
  }

  function invalidate() {
    boundary.current = { routeKey: boundary.current.routeKey, freshSince: Date.now() };
    render(value => value + 1);
  }
  function observe(next: ThreadDetail) {
    const receivedAt = Date.now();
    const response = { receivedAt };
    read(next.id, { activity: next.teamWork?.activity, work: next.teamWork, response, freshSince: boundary.current.freshSince, now: receivedAt }, states.current);
    observations.current.set(next.id, { thread: next, response, boundary: boundary.current });
    scheduleExpiry();
    render(value => value + 1);
  }
  function fail(id: string, error: unknown) {
    const previous = observations.current.get(id);
    if (previous) observations.current.set(id, { ...previous, response: { ...previous.response, failed: true, status: error instanceof ApiError ? error.status : undefined } });
    render(value => value + 1);
  }
  function invalidateList() {
    listBoundary.current = { routeKey: listBoundary.current.routeKey, freshSince: Date.now() };
    render(value => value + 1);
  }
  function listReadBoundary() { return listBoundary.current; }
  function observeList(presentations: NonNullable<ThreadActivityReaderInput["presentation"]>[], observedBoundary: object = listBoundary.current, returnedRawRows: ThreadSummary[] = []) {
    if (observedBoundary !== listBoundary.current) return;
    const receivedAt = Date.now();
    for (const next of returnedRawRows) {
      read(next.id, {
        activity: next.teamWork?.activity, response: { receivedAt },
        freshSince: listBoundary.current.freshSince, now: receivedAt,
      });
    }
    for (const presentation of presentations) {
      const next = presentation.owner;
      listObservations.current.set(next.id, { thread: next, response: { receivedAt }, boundary: observedBoundary });
      read(next.id, {
        activity: next.teamWork?.activity, presentation, response: { receivedAt },
        freshSince: listBoundary.current.freshSince, now: receivedAt,
      }, listStates.current);
    }
    scheduleExpiry();
    render(value => value + 1);
  }
  function failList(error: unknown, observedBoundary: object = listBoundary.current) {
    if (observedBoundary !== listBoundary.current) return;
    for (const [id, previous] of listObservations.current) {
      listObservations.current.set(id, { ...previous, response: { ...previous.response, failed: true, status: error instanceof ApiError ? error.status : undefined } });
    }
    render(value => value + 1);
  }
  function listStatus(presentation: NonNullable<ThreadActivityReaderInput["presentation"]>): ThreadActivityStatus {
    const { owner } = presentation;
    const observation = listObservations.current.get(owner.id);
    return read(owner.id, {
      activity: (observation?.thread ?? owner).teamWork?.activity,
      presentation,
      response: observation?.boundary === listBoundary.current ? observation.response : { receivedAt: null },
      freshSince: listBoundary.current.freshSince,
      now: Date.now(),
    }, listStates.current);
  }
  function missingListStatus(id: string): ThreadActivityStatus {
    return read(id, {
      activity: undefined,
      response: { receivedAt: null },
      freshSince: listBoundary.current.freshSince,
      now: Date.now(),
    }, listStates.current);
  }
  const observation = thread ? observations.current.get(thread.id) : undefined;
  const source = observation?.thread ?? thread;
  const input = {
    activity: source?.teamWork?.activity,
    work: source?.teamWork,
    response: observation?.boundary === boundary.current ? observation.response : { receivedAt: null },
    freshSince: boundary.current.freshSince,
    now: Date.now(),
  };
  const status = thread ? read(thread.id, input, states.current) : readThreadActivity(input);
  return { status: { animate: status.animate, label: status.label }, observe, fail, invalidate, listStatus, missingListStatus, observeList, failList, invalidateList, listReadBoundary };
}

/** Key by the route: cached detail stays static until this route's own read answers. */
export function ThreadActivityRead({ id, onRead, onFailure, onBoundary }: {
  id: string;
  onRead: (thread: ThreadDetail) => void;
  onFailure: (id: string, error: unknown) => void;
  onBoundary: () => void;
}) {
  const callbacks = useRef({ onRead, onFailure, onBoundary });
  callbacks.current = { onRead, onFailure, onBoundary };
  useMountEffect(() => {
    let controller: AbortController;
    let refresh: () => Promise<void>;
    function restart() {
      controller?.abort();
      callbacks.current.onBoundary();
      const current = controller = new AbortController();
      refresh = singleFlight(async () => {
        try {
          const next = await request<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(id)}`, { signal: current.signal });
          if (!current.signal.aborted) callbacks.current.onRead(next);
        } catch (error) {
          if (!current.signal.aborted) callbacks.current.onFailure(id, error);
        }
      });
      if (!document.hidden) queueMicrotask(() => { if (!current.signal.aborted) void refresh(); });
    }
    function wake() { if (!document.hidden) restart(); }
    function visibility() {
      if (document.hidden) {
        controller.abort();
        callbacks.current.onBoundary();
      } else restart();
    }
    restart();
    const timer = window.setInterval(() => { if (!document.hidden) void refresh(); }, 3000);
    window.addEventListener("focus", wake);
    window.addEventListener("online", wake);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      controller.abort();
      window.clearInterval(timer);
      window.removeEventListener("focus", wake);
      window.removeEventListener("online", wake);
      document.removeEventListener("visibilitychange", visibility);
    };
  });
  return null;
}
