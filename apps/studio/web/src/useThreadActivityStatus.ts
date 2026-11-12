import { useRef, useState } from "react";
import { ApiError, request } from "./api";
import { singleFlight } from "./single-flight.mjs";
import { useMountEffect } from "./hooks/useMountEffect";
import { readThreadActivity, THREAD_ACTIVITY_FRESHNESS_MS } from "./thread-activity.mjs";
import type { ThreadActivityReaderInput, ThreadActivityReaderState } from "./thread-activity.mjs";
import type { ThreadDetail } from "./thread-shapes";

type Observation = {
  thread: ThreadDetail;
  response: ThreadActivityReaderInput["response"];
  boundary: object;
};
export type ThreadActivityStatus = { animate: boolean; label: string };

/** One browser observation clock and terminal memory shared by the open thread's surfaces. */
export function useThreadActivityStatus(routeKey: string, thread?: ThreadDetail) {
  const [, render] = useState(0);
  const observations = useRef(new Map<string, Observation>());
  const states = useRef(new Map<string, ThreadActivityReaderState>());
  const boundary = useRef({ routeKey, freshSince: Date.now() });
  const expiry = useRef<number | undefined>(undefined);
  if (boundary.current.routeKey !== routeKey) boundary.current = { routeKey, freshSince: Date.now() };
  useMountEffect(() => () => window.clearTimeout(expiry.current));
  function scheduleExpiry() {
    window.clearTimeout(expiry.current);
    const now = Date.now();
    const deadlines = [...observations.current.values()]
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
    const result = readThreadActivity({ activity: next.teamWork?.activity, work: next.teamWork, response, freshSince: boundary.current.freshSince, now: receivedAt }, states.current.get(next.id));
    states.current.set(next.id, result.state);
    observations.current.set(next.id, { thread: next, response, boundary: boundary.current });
    scheduleExpiry();
    render(value => value + 1);
  }
  function fail(id: string, error: unknown) {
    const previous = observations.current.get(id);
    if (previous) observations.current.set(id, { ...previous, response: { ...previous.response, failed: true, status: error instanceof ApiError ? error.status : undefined } });
    render(value => value + 1);
  }
  const observation = thread ? observations.current.get(thread.id) : undefined;
  const source = observation?.thread ?? thread;
  const result = readThreadActivity({
    activity: source?.teamWork?.activity,
    work: source?.teamWork,
    response: observation?.boundary === boundary.current ? observation.response : { receivedAt: null },
    freshSince: boundary.current.freshSince,
    now: Date.now(),
  }, thread ? states.current.get(thread.id) : undefined);
  if (thread) states.current.set(thread.id, result.state);
  return { status: { animate: result.animate, label: result.label }, observe, fail, invalidate };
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
      if (!document.hidden) void refresh();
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
