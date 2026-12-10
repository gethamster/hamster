// A line diff of two texts for the knowledge version history: each line kept, added or removed.

/** Above this many line pairs the diff is not computed line by line (memory is O(n×m)). */
const MAX_CELLS = 4_000_000;

/**
 * @param {string} before
 * @param {string} after
 * @returns {{ kind: "same" | "add" | "del", text: string }[]}
 */
export function lineDiff(before, after) {
  const a = before ? before.split("\n") : [];
  const b = after ? after.split("\n") : [];
  if (before === after) {
    return a.map(text => ({ kind: "same", text }));
  }

  let prefix = 0;
  const minLen = Math.min(a.length, b.length);
  while (prefix < minLen && a[prefix] === b[prefix]) {
    prefix++;
  }

  let suffix = 0;
  const maxSuffix = minLen - prefix;
  while (suffix < maxSuffix && a[a.length - 1 - suffix] === b[b.length - 1 - suffix]) {
    suffix++;
  }

  const aMidLen = a.length - prefix - suffix;
  const bMidLen = b.length - prefix - suffix;

  const out = [];
  for (let k = 0; k < prefix; k++) out.push({ kind: "same", text: a[k] });

  if (aMidLen === 0) {
    for (let k = prefix; k < b.length - suffix; k++) out.push({ kind: "add", text: b[k] });
  } else if (bMidLen === 0) {
    for (let k = prefix; k < a.length - suffix; k++) out.push({ kind: "del", text: a[k] });
  } else if (aMidLen * bMidLen > MAX_CELLS) {
    // ponytail: plain LCS table; an oversized changed middle shows as all removed then all added while preserving unchanged prefix/suffix.
    for (let k = prefix; k < a.length - suffix; k++) out.push({ kind: "del", text: a[k] });
    for (let k = prefix; k < b.length - suffix; k++) out.push({ kind: "add", text: b[k] });
  } else {
    const width = bMidLen + 1;
    const table = new Uint32Array((aMidLen + 1) * width);
    for (let i = aMidLen - 1; i >= 0; i--) {
      const aLine = a[prefix + i];
      for (let j = bMidLen - 1; j >= 0; j--) {
        table[i * width + j] = aLine === b[prefix + j]
          ? table[(i + 1) * width + j + 1] + 1
          : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
      }
    }
    let i = 0, j = 0;
    while (i < aMidLen && j < bMidLen) {
      if (a[prefix + i] === b[prefix + j]) { out.push({ kind: "same", text: a[prefix + i] }); i++; j++; }
      else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) out.push({ kind: "del", text: a[prefix + i++] });
      else out.push({ kind: "add", text: b[prefix + j++] });
    }
    while (i < aMidLen) out.push({ kind: "del", text: a[prefix + i++] });
    while (j < bMidLen) out.push({ kind: "add", text: b[prefix + j++] });
  }

  for (let k = a.length - suffix; k < a.length; k++) out.push({ kind: "same", text: a[k] });
  return out;
}
