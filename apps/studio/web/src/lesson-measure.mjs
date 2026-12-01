// How a lesson did on the threads it reached, in plain words for its page (item L1 of "What
// Hamster OSS can take from AgentRun"). The server counts threads; this only words them.

const threads = n => `${n} ${n === 1 ? "thread" : "threads"}`;

/** "1 merged, 2 rejected": the outcomes that happened, in a fixed order. */
const endedLine = ended => {
  const parts = [
    [ended.merged, "merged"],
    [ended.rejected, "rejected"],
    [ended.reworked, "reworked"],
    [ended.deliveryFailed, "delivery failed"],
    [ended.retried, "delivery retried"],
  ].filter(([n]) => n > 0).map(([n, word]) => `${n} ${word}`);
  return parts.length ? `How that work ended: ${parts.join(", ")}.` : "None of that work has a merged, rejected or failed outcome yet.";
};

/** The lines a lesson's page shows, or null when the server sent no measure. */
export function lessonMeasureLines(measure) {
  if (!measure?.threads) return null;
  const t = measure.threads;
  if (!t.served && !t.opened && !t.cited) {
    return { lines: ["No thread has been served this lesson yet."], flags: [], note: measure.note ?? null };
  }
  const by = [
    t.servedToDeliveries ? `${t.servedToDeliveries} by delivery` : null,
    t.servedToLocalSessions ? `${t.servedToLocalSessions} by local sessions` : null,
  ].filter(Boolean);
  const lines = [
    `Served to ${threads(t.served)}${by.length ? ` (${by.join(", ")})` : ""}.`,
    `Opened on ${threads(t.opened)}, cited on ${threads(t.cited)}.`,
    endedLine(measure.ended ?? {}),
  ];
  const flags = (measure.worthALook ?? []).map(flag => flag.text).filter(Boolean);
  return { lines, flags, note: measure.note ?? null };
}
