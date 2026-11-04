// Plain-language lines for the Vocabulary changed feed.
const VERBS = {
  create: "learned",
  revise: "revised",
  merge: "merged",
  retire: "retired",
  drop_anchor: "dropped an anchor from",
  resolve_clash: "resolved a clash on",
  correct: "corrected",
  seed: "added starter term",
  undo: "undid a change to",
  not_a_term: "marked as not a term",
};

/** "System vocabulary learned Pitch" or "Sam corrected Pitch (was Brief)". */
export function describeChange(change) {
  const verb = VERBS[change.operation] || change.operation;
  const name = change.summary?.preferred || "a term";
  const before = change.summary?.before && change.summary.before !== name ? ` (was ${change.summary.before})` : "";
  return `${change.by} ${verb} ${name}${before}`;
}

/** Extra detail: names added, an anchor, or a merge target. */
export function changeDetail(change) {
  const s = change.summary || {};
  if (s.anchor) return `Anchor ${s.anchor}`;
  if (s.phrase) return `"${s.phrase}" now names only one term`;
  const names = (s.names || []).filter(n => n && n !== s.preferred);
  if (names.length) return `Names: ${names.join(", ")}`;
  if (s.definition) return s.definition;
  return "";
}

/** Undo is offered once, for changes not yet undone, to people who can edit knowledge. */
export function canUndo(change, canEdit) {
  return Boolean(canEdit && !change.undoneAt && !["undo", "not_a_term"].includes(change.operation));
}

/** Splits a comma-separated field into trimmed names. */
export function names(text) {
  return String(text || "").split(",").map(s => s.trim()).filter(Boolean);
}
