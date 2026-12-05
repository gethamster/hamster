import { useRef, useState } from "react";
import { ApiError, requestConditional } from "./api";
import { pollActivity } from "./activity-poll.mjs";
import { useMountEffect } from "./hooks/useMountEffect";
import { readThreadActivity, THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";
import type { ThreadActivityReaderInput, ThreadActivityReaderState } from "./thread-activity.mjs";
import { lastIssued, trackThreadRequest } from "./thread-requests.mjs";
import type { ThreadDetail, ThreadSummary } from "./thread-shapes";

type Observation = {
  thread: ThreadSummary | ThreadDetail;
  response: ThreadActivityReaderInput["response"];
  /** The list scope the observation was read in; a detail observation has none. */
  scope?: string;
};

export type ThreadActivityStatus = { animate: boolean; label: string };

/**
 * One expiry clock; labels belong to each source, terminal facts to the execution. Every status is
 * judged by its own observation's age (Date.now(), the wall clock, which keeps advancing while the
 * machine sleeps), its latest refresh failing, or a newer observation; never by an event. A wake
 * (focus, online, return to the tab) only re-reads the clock here, so an observation older than the
 * limit shows as out of date at once, and one inside it keeps its state until the new read answers.
 * `listScope` is the organization the list reads; a list response from another scope is ignored.
 */
export function useThreadActivityStatus(thread: ThreadDetail | undefined, listScope: string) {
  const [, render] = useState(0);
  const observations = useRef(new Map<string, Observation>());
  const listObservations = useRef(new Map<string, Observation>());
  const states = useRef(new Map<string, ThreadActivityReaderState>());
  const listStates = useRef(new Map<string, ThreadActivityReaderState>());
  const terminals = useRef(new Map<string, Map<string, NonNullable<ThreadActivityReaderInput["activity"]>>>());
  const expiry = useRef<number | undefined>(undefined);
  useMountEffect(() => {
    const recheck = () => { render(value => value + 1); scheduleExpiry(); };
    window.addEventListener("focus", recheck);
    window.addEventListener("online", recheck);
    document.addEventListener("visibilitychange", recheck);
    return () => {
      window.clearTimeout(expiry.current);
      window.removeEventListener("focus", recheck);
      window.removeEventListener("online", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  });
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

  function observe(next: ThreadDetail) {
    const previous = observations.current.get(next.id);
    const receivedAt = Date.now();
    const response = { receivedAt };
    const prevResult = previous ? readThreadActivity({
      activity: previous.thread.teamWork?.activity,
      work: previous.thread.teamWork,
      response: previous.response,
      now: receivedAt,
    }, states.current.get(next.id)) : null;
    const nextResult = read(next.id, { activity: next.teamWork?.activity, work: next.teamWork, response, now: receivedAt }, states.current);
    observations.current.set(next.id, { thread: next, response });
    scheduleExpiry();
    const unchanged = prevResult !== null
      && !previous?.response.failed
      && prevResult.animate === nextResult.animate
      && prevResult.label === nextResult.label;
    if (!unchanged) render(value => value + 1);
  }
  function touch(id: string) {
    const previous = observations.current.get(id);
    if (!previous) return;
    const now = Date.now();
    const wasStale = Boolean(previous.response.failed)
      || previous.response.receivedAt === null
      || now - previous.response.receivedAt >= THREAD_ACTIVITY_FRESHNESS_MS;
    const response = { receivedAt: now };
    read(id, { activity: previous.thread.teamWork?.activity, work: previous.thread.teamWork, response, now }, states.current);
    observations.current.set(id, { ...previous, response });
    scheduleExpiry();
    if (wasStale) render(value => value + 1);
  }
  function fail(id: string, error: unknown) {
    const previous = observations.current.get(id);
    if (previous) observations.current.set(id, { ...previous, response: { ...previous.response, failed: true, status: error instanceof ApiError ? error.status : undefined } });
    render(value => value + 1);
  }
  function observeList(presentations: NonNullable<ThreadActivityReaderInput["presentation"]>[], scope: string = listScope, returnedRawRows: ThreadSummary[] = []) {
    if (scope !== listScope) return;
    const receivedAt = Date.now();
    for (const next of returnedRawRows) {
      read(next.id, { activity: next.teamWork?.activity, response: { receivedAt }, now: receivedAt });
    }
    for (const presentation of presentations) {
      const next = presentation.owner;
      listObservations.current.set(next.id, { thread: next, response: { receivedAt }, scope });
      read(next.id, {
        activity: next.teamWork?.activity, presentation, response: { receivedAt }, now: receivedAt,
      }, listStates.current);
    }
    scheduleExpiry();
    render(value => value + 1);
  }
  function touchList(scope: string = listScope) {
    if (scope !== listScope) return;
    const now = Date.now();
    let changed = false;
    for (const [id, previous] of listObservations.current) {
      if (previous.scope !== scope) continue;
      if (previous.response.failed || previous.response.receivedAt === null || now - previous.response.receivedAt >= THREAD_ACTIVITY_FRESHNESS_MS) {
        changed = true;
      }
      listObservations.current.set(id, { ...previous, response: { receivedAt: now } });
    }
    scheduleExpiry();
    if (changed) render(value => value + 1);
  }
  function failList(error: unknown, scope: string = listScope) {
    if (scope !== listScope) return;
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
      response: observation?.scope === listScope ? observation.response : { receivedAt: null },
      now: Date.now(),
    }, listStates.current);
  }
  function missingListStatus(id: string): ThreadActivityStatus {
    return read(id, { activity: undefined, response: { receivedAt: null }, now: Date.now() }, listStates.current);
  }
  const observation = thread ? observations.current.get(thread.id) : undefined;
  const source = observation?.thread ?? thread;
  const input = {
    activity: source?.teamWork?.activity,
    work: source?.teamWork,
    response: observation ? observation.response : { receivedAt: null },
    now: Date.now(),
  };
  const status = thread ? read(thread.id, input, states.current) : readThreadActivity(input);
  return { status: { animate: status.animate, label: status.label }, observe, touch, fail, listStatus, missingListStatus, observeList, touchList, failList };
}

/** Key by the route: the open thread's read starts at once and repeats while the tab is visible.
 * Uses conditional `If-None-Match` (`304 Not Modified`) so unchanged polls keep existing state
 * without parsing JSON or triggering unnecessary re-renders.
 * `onRead` gets the read's ticket (`thread-requests.mjs`), so a caller can tell a read issued after a moment.
 * `onFailure`'s `started` is true for the read made on opening the thread (the first to settle),
 * which the person started; the polls that follow are not theirs. */
export function ThreadActivityRead({ id, onRead, onNotModified, onFailure }: {
  id: string;
  onRead: (thread: ThreadDetail, ticket: number) => void;
  onNotModified?: (id: string, ticket: number) => void;
  onFailure: (id: string, error: unknown, started: boolean) => void;
}) {
  const callbacks = useRef({ onRead, onNotModified, onFailure });
  callbacks.current = { onRead, onNotModified, onFailure };
  useMountEffect(() => {
    let opening = true;
    let etag: string | null = null;
    return pollActivity({
      live: true,
      generation: signal => async () => {
        try {
          const read = trackThreadRequest(id, requestConditional<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(id)}`, etag, { signal }));
          const ticket = lastIssued();
          const result = await read;
          if (signal.aborted) return;
          opening = false;
          if (result.status === 304) {
            if (result.etag) etag = result.etag;
            callbacks.current.onNotModified?.(id, ticket);
            return;
          }
          etag = result.etag;
          callbacks.current.onRead(result.data, ticket);
        } catch (error) {
          if (signal.aborted) return;
          etag = null;
          const started = opening;
          opening = false;
          callbacks.current.onFailure(id, error, started);
        }
      },
      // Each generation's first read waits a microtask, and is dropped if that generation ended first.
      begin: (refresh, signal) => {
        if (!document.hidden) queueMicrotask(() => { if (!signal.aborted) void refresh(); });
      },
    });
  });
  return null;
}
