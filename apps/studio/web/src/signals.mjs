const views = new Set(["issues", "incidents", "inference"]);

export function isSignalsHash(hash) {
  return new URLSearchParams(String(hash).replace(/^#/, "")).has("signals");
}

export function signalsRoute(hash) {
  const params = new URLSearchParams(String(hash).replace(/^#/, ""));
  const view = params.get("view");
  return { view: views.has(view) ? view : "issues", signal: params.get("signal") || "" };
}

export function signalsHash(view, signal = "") {
  const params = new URLSearchParams("signals");
  params.set("view", views.has(view) ? view : "issues");
  if (signal) params.set("signal", signal);
  return params.toString().replace("signals=", "signals");
}

export function signalKey(item) {
  return item.id || [item.trace_id, item.span_id || item.timestamp].filter(Boolean).join(":");
}

export function inferenceReference(reference) {
  const match = /:trace:([a-f0-9]+):span:([a-f0-9]+)$/i.exec(reference || "");
  return match ? `${match[1]}:${match[2]}` : "";
}

export function signalLabel(value = "") {
  const labels = {
    "inference.failed": "Inference failed", "openrouter.chat": "OpenRouter",
    "tuara.chat": "Tuara", "openai.responses": "OpenAI", "codex.responses": "Codex",
    "anthropic.messages": "Anthropic", "google.vertex.chat": "Vertex AI",
  };
  return Object.hasOwn(labels, value) ? labels[value] : value.replaceAll(/[._]/g, " ").replace(/^./, first => first.toUpperCase());
}

export function signalDuration(value) {
  if (value == null || !Number.isFinite(value)) return "—";
  return value < 1000 ? `${Math.round(value)} ms` : `${(value / 1000).toFixed(2)} s`;
}
