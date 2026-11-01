// Retired Build setup has no writable replacement. Keep historical previews readable.
export function normalizeThreadView(view, revision) {
  if (view === 'brief') return revision > 0 ? 'prototype' : 'conversation';
  if (view === 'prototype' && !(revision > 0)) return 'conversation';
  return view;
}
