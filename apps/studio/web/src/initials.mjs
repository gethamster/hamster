const GRAPHEMES = new Intl.Segmenter(undefined, { granularity: "grapheme" });

function firstGrapheme(part) {
  for (const { segment } of GRAPHEMES.segment(part)) return segment;
  return "";
}

/** Up to two uppercase initials from a display name. Whole grapheme clusters,
 * so a joined emoji or combining mark never splits into a broken glyph. */
export function initials(name) {
  const parts = name.trim().split(/\s+/).slice(0, 2);
  return parts.map(firstGrapheme).join("").toUpperCase();
}
