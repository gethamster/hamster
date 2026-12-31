const views = new Set(["traces", "metrics", "incidents", "issues", "inference", "alerts", "errors"]);
const routeFields = ["project", "start", "end", "scope", "environment", "span", "service", "aggregation", "attribute", "attribute_value", "group_by"];

export function isSignalsHash(hash) {
  return new URLSearchParams(String(hash).replace(/^#/, "")).has("signals");
}

/** @returns {{view: import("./signals-types").SignalView, signal: string} & Partial<Record<string, string>>} */
export function signalsRoute(hash) {
  const params = new URLSearchParams(String(hash).replace(/^#/, ""));
  const view = params.get("view");
  return {
    view: views.has(view) ? view : "traces",
    signal: params.get("signal") || "",
    ...Object.fromEntries(routeFields.filter(field => params.get(field)).map(field => [field, params.get(field)])),
  };
}

export function signalsHash(view, signal = "", context = {}) {
  const params = new URLSearchParams("signals");
  params.set("view", views.has(view) ? view : "traces");
  if (signal) params.set("signal", signal);
  for (const field of routeFields) {
    if (context[field]) params.set(field, context[field]);
  }
  return params.toString().replace("signals=", "signals");
}

export function signalKey(item) {
  return item.id || [item.trace_id, item.span_id || item.timestamp].filter(Boolean).join(":");
}

export function inferenceReference(reference) {
  const match = /:trace:([a-f0-9]+):span:([a-f0-9]+)$/i.exec(reference || "");
  return match ? `${match[1]}:${match[2]}` : "";
}

/** An answer, and the incident of this project that Studio's last line names. The rest of the answer is the model's, so no
 * address in it becomes a link.
 * @param {string} summary
 * @param {string} project */
export function answerIncident(summary, project) {
  const line = /\n\nIncident: \S+\/projects\/([0-9a-f-]{36})\/incidents\/([0-9a-f-]{36})$/i.exec(summary);
  return line && line[1] === project ? { text: summary.slice(0, line.index), incident: line[2] } : { text: summary, incident: "" };
}

export function signalLabel(value = "") {
  const labels = {
    "github": "GitHub",
    "inference.failed": "Inference failed", "openrouter.chat": "OpenRouter",
    "tuara.chat": "Tuara", "openai.responses": "OpenAI", "codex.responses": "Codex",
    "anthropic.messages": "Anthropic", "google.vertex.chat": "Vertex AI",
  };
  return Object.hasOwn(labels, value) ? labels[value] : value.replaceAll(/[._]/g, " ").replace(/^./, first => first.toUpperCase());
}

/** Plain words for what a Feedback report is about. A missing value is a tool report. */
/** The telemetry sources the project can filter by, as Studio lists them, with any source that sent telemetry. */
export function sourceChoices(sources) {
  return [...new Set([...(sources?.scopes ?? []), ...(sources?.items ?? []).map(item => item.scope)])].filter(Boolean);
}

export function feedbackAbout(about) {
  return about === "product" ? "Product" : "Tool";
}

/** @param {number | null | undefined} value */
export function signalDuration(value) {
  if (value == null || !Number.isFinite(value)) return "—";
  if (value > 0 && value < 0.001) return `${Math.round(value * 1_000_000)} ns`;
  if (value > 0 && value < 1) return `${Math.round(value * 1000)} μs`;
  return value < 1000 ? `${Math.round(value)} ms` : `${(value / 1000).toFixed(2)} s`;
}

export function signalQuery(path, values) {
  const params = new URLSearchParams();
  for (const [name, value] of Object.entries(values)) {
    if (value != null && value !== "") params.set(name, String(value));
  }
  return params.size ? `${path}?${params}` : path;
}

export function signalWindow(hours, now = Date.now()) {
  return { start: new Date(now - hours * 3600_000).toISOString(), end: new Date(now).toISOString() };
}

/** What to say beside one application error of a trace: nothing when all its text is shown. */
export function traceErrorNote({ message, stacktrace, cut }) {
  if (message || stacktrace) return cut ? "The error text was too long. Only part of it is shown." : "";
  return cut ? "The error text was too long to show." : "The app sent no message or stack for this error.";
}

export function traceWindow(timestamp, fallback) {
  const observed = Date.parse(timestamp);
  if (!Number.isFinite(observed)) return fallback;
  const end = Math.min(Date.now(), observed + 3600_000);
  return { start: new Date(Math.min(observed - 3600_000, end - 3600_000)).toISOString(), end: new Date(end).toISOString() };
}

export function metricKey(metric) {
  return JSON.stringify([metric.name, metric.type, metric.unit]);
}

/**
 * The unit as shown after a value: none for "1", OpenTelemetry's unit for a plain count or ratio, nor for a note in
 * braces such as "{request}", which means the same.
 * @param {string} unit
 * @param {boolean} [perSecond]
 */
export function unitLabel(unit, perSecond = false) {
  const shown = /^(1|\{[^{}]*\})$/.test(unit) ? "" : unit;
  return perSecond ? (shown ? `${shown}/s` : "per second") : shown;
}

export function metricSelection(key) {
  try {
    const parts = JSON.parse(key);
    if (Array.isArray(parts) && parts.length === 3 && parts.every(part => typeof part === "string") && parts[0]
      && ["gauge", "sum", "histogram", "exponential_histogram", "summary"].includes(parts[1])) {
      return { name: parts[0], type: parts[1], unit: parts[2] };
    }
  } catch { /* An unrecognized link has no metric selection. */ }
  return null;
}

export function traceSpanKey(span) {
  return JSON.stringify([span.scope, span.environment, span.span_id]);
}

/**
 * @param {import("./signals-types").TraceSpan[]} spans
 * @returns {{key: string, depth: number, span: import("./signals-types").TraceSpan}[]}
 */
export function traceRows(spans) {
  const items = new Map(spans.map(span => [traceSpanKey(span), span]));
  const children = new Map();
  const roots = [];
  for (const [key, span] of items) {
    const parent = traceSpanKey({ ...span, span_id: span.parent_span_id ?? "" });
    if (parent === key || !items.has(parent)) roots.push(key);
    else {
      if (!children.has(parent)) children.set(parent, []);
      children.get(parent).push(key);
    }
  }
  const visited = new Set();
  const rows = [];
  for (const key of [...roots, ...items.keys()]) {
    const stack = [{ key, depth: 0 }];
    while (stack.length) {
      const row = stack.pop();
      if (visited.has(row.key)) continue;
      visited.add(row.key);
      rows.push({ key: row.key, depth: row.depth, span: items.get(row.key) });
      for (const child of (children.get(row.key) || []).toReversed()) stack.push({ key: child, depth: row.depth + 1 });
    }
  }
  return rows;
}

/** ClickHouse preserves nanoseconds. Convert relative offsets after subtracting the origin. */
export function timestampNanos(timestamp) {
  const whole = Date.parse(timestamp);
  if (!Number.isFinite(whole)) return null;
  const fraction = /\.(\d+)(?:Z|[+-]\d{2}:?\d{2})$/i.exec(timestamp)?.[1] ?? "";
  return BigInt(whole) * 1_000_000n + BigInt(fraction.padEnd(9, "0").slice(3, 9));
}

/** @returns {{time: number, value: number}[][]} */
export function metricSegments(points, stepSeconds) {
  const sorted = [...points].sort((left, right) => Date.parse(left.timestamp) - Date.parse(right.timestamp));
  /** @type {{time: number, value: number}[][]} */
  const segments = [];
  let previousTime = -Infinity;
  for (const point of sorted) {
    const time = Date.parse(point.timestamp);
    if (!Number.isFinite(time) || !Number.isFinite(point.value)) {
      previousTime = -Infinity;
      continue;
    }
    if (!Number.isFinite(previousTime) || (stepSeconds > 0 && time - previousTime > stepSeconds * 1500)) segments.push([]);
    segments.at(-1).push({ time, value: point.value });
    previousTime = time;
  }
  return segments;
}

/**
 * How an incident's value stands against its threshold, from the operator of the rule that
 * opened it: gt "Above", gte "At or above", lt "Below", lte "At or below", any other "".
 * @param {string | undefined} operator
 */
export function thresholdComparison(operator) {
  return { gt: "Above", gte: "At or above", lt: "Below", lte: "At or below" }[operator ?? ""] ?? "";
}

/** @param {number} share */
const percent = share => `${Math.round(share * 1000) / 10}%`;

/**
 * A product incident's failure as a sentence: "4 of 40 requests failed (10%), at or above 5%"
 * for a route, "3 error logs, at or above 1" for error logs.
 * @param {{ value: number, threshold: number, operator?: string, product: { requests?: number } }} evidence
 */
export function productFailure(evidence) {
  const comparison = thresholdComparison(evidence.operator).toLowerCase() || "against";
  const requests = evidence.product.requests;
  if (requests) {
    const failed = Math.round(evidence.value * requests);
    const unit = requests === 1 ? "request" : "requests";
    return `${failed} of ${requests} ${unit} failed (${percent(evidence.value)}), ${comparison} ${percent(evidence.threshold)}`;
  }
  const logs = evidence.value === 1 ? "error log" : "error logs";
  return `${evidence.value} ${logs}, ${comparison} ${evidence.threshold}`;
}

/**
 * What an incident or issue without a summary is called: a product incident's service and
 * route or exception type, or a metric incident's metric name.
 * @param {{ service?: string, evidence?: { name?: string, product?: { route?: string, errors?: { error_type?: string }[] } } }} item
 */
export function evidenceTitle(item) {
  const product = item.evidence?.product;
  if (!product) return item.evidence?.name || "";
  const target = product.route || product.errors?.find(error => error.error_type)?.error_type;
  return [item.service, target].filter(Boolean).join(": ");
}

/**
 * One row of a product incident's error groups. Signals' `group_id` leaves out the release
 * and revision, so one exception type on two revisions is two rows with one `group_id`.
 * @param {{ group_id: string, release?: string, source_revision?: string }} group
 */
export function errorRowKey(group) {
  return [group.group_id, group.release ?? "", group.source_revision ?? ""].join("|");
}
