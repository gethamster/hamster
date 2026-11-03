/** Up to two uppercase initials from a display name. Whole code points, so an
 * emoji or astral letter never splits into a lone surrogate. */
export function initials(name) {
  return name.trim().split(/\s+/).map((part) => Array.from(part)[0] ?? "").slice(0, 2).join("").toUpperCase();
}
