// @ts-check
import { PRODUCT_NAME } from "./product-name.mjs";
import { shortDate } from "./reader-dates.mjs";
/** Studio-wide search (Cmd+K): ranked partial-token + fuzzy matching and result grouping. */

const WORD_SEPARATOR = /[\s_./:-]/;

/** @param {string} candidate @param {number} index */
function isWordBoundary(candidate, index) {
  if (index === 0) return true;
  const previous = candidate[index - 1] ?? "";
  const current = candidate[index] ?? "";
  return WORD_SEPARATOR.test(previous) || (previous === previous.toLowerCase() && previous !== previous.toUpperCase() && current === current.toUpperCase() && current !== current.toLowerCase());
}

/** Splits text into lowercase alphanumeric words, splitting camelCase too.
 * @param {string} text */
function extractWords(text) {
  return text
    .replace(/([a-z\d])([A-Z])/g, "$1 $2")
    .toLowerCase()
    .split(/[^a-z\d]+/)
    .filter(Boolean);
}

/** Subsequence match score in [0, 0.68]. Rejects loosely scattered non-boundary matches.
 * @param {string} queryLower @param {string} candidateRaw @param {boolean} requireCompact */
function subsequenceScore(queryLower, candidateRaw, requireCompact) {
  if (!queryLower || !candidateRaw || queryLower.length > candidateRaw.length) return 0;
  const candidateLower = candidateRaw.toLowerCase();
  let candidateIndex = 0;
  let previousMatchIndex = -2;
  let firstMatchIndex = -1;
  let lastMatchIndex = -1;
  let allStructured = true;
  let rawScore = 0;

  for (const ch of queryLower) {
    const matchIndex = candidateLower.indexOf(ch, candidateIndex);
    if (matchIndex === -1) return 0;
    const isConsecutive = matchIndex === previousMatchIndex + 1;
    const isBoundary = isWordBoundary(candidateRaw, matchIndex);
    if (firstMatchIndex === -1) firstMatchIndex = matchIndex;
    if (previousMatchIndex !== -2 && !isConsecutive && !isBoundary) {
      allStructured = false;
    }
    const consecutiveBonus = isConsecutive ? 1.5 : 0;
    const boundaryBonus = isBoundary ? 0.3 : 0;
    const positionBonus = 1 - matchIndex / candidateLower.length;
    rawScore += 1 + consecutiveBonus + boundaryBonus + positionBonus;
    previousMatchIndex = matchIndex;
    lastMatchIndex = matchIndex;
    candidateIndex = matchIndex + 1;
  }

  const span = lastMatchIndex - firstMatchIndex + 1;
  const maxCompactSpan = queryLower.length * 2 + 2;
  if (requireCompact && !allStructured && span > maxCompactSpan) {
    return 0;
  }

  const characterScore = rawScore / (queryLower.length * 3.8);
  const coverageScore = queryLower.length / candidateLower.length;
  const compactness = queryLower.length / span;
  return Math.min(0.68, (characterScore * 0.6 + coverageScore * 0.2 + compactness * 0.2) * 0.68);
}

/** Optimal string alignment (Damerau-Levenshtein) edit distance supporting transpositions.
 * @param {string} left @param {string} right */
function editDistance(left, right) {
  const rows = left.length + 1;
  const cols = right.length + 1;
  const dp = Array.from({ length: rows }, () => new Array(cols).fill(0));
  for (let i = 0; i < rows; i += 1) dp[i][0] = i;
  for (let j = 0; j < cols; j += 1) dp[0][j] = j;
  for (let i = 1; i < rows; i += 1) {
    for (let j = 1; j < cols; j += 1) {
      const cost = left[i - 1] === right[j - 1] ? 0 : 1;
      let best = Math.min(dp[i - 1][j] + 1, dp[i][j - 1] + 1, dp[i - 1][j - 1] + cost);
      if (i > 1 && j > 1 && left[i - 1] === right[j - 2] && left[i - 2] === right[j - 1]) {
        best = Math.min(best, dp[i - 2][j - 2] + 1);
      }
      dp[i][j] = best;
    }
  }
  return dp[left.length][right.length];
}

/** Typo-tolerant score in [0, 0.55] against candidate words (handles transpositions/omissions).
 * @param {string} queryLower @param {string} candidateRaw */
function typoScore(queryLower, candidateRaw) {
  if (queryLower.length < 4 || queryLower.length > 32) return 0;
  const maxDistance = Math.min(2, Math.max(1, Math.floor(queryLower.length / 4)));
  const words = extractWords(candidateRaw);
  let best = 0;
  for (const word of words) {
    if (Math.abs(word.length - queryLower.length) <= maxDistance) {
      const dist = editDistance(queryLower, word);
      if (dist <= maxDistance) {
        const candidateScore = 0.5 - dist * 0.12 + (Math.min(queryLower.length, word.length) / Math.max(queryLower.length, word.length)) * 0.05;
        if (candidateScore > best) best = candidateScore;
      }
    } else if (word.length > queryLower.length + maxDistance) {
      // Allow typo against a prefix of a longer word (e.g. "notfi" vs "notifications").
      const prefix = word.slice(0, queryLower.length);
      const dist = editDistance(queryLower, prefix);
      if (dist === 1) {
        const candidateScore = 0.38 + (queryLower.length / word.length) * 0.05;
        if (candidateScore > best) best = candidateScore;
      }
    }
  }
  return Math.min(0.55, best);
}

/** Checks if `needle` occurs at a word boundary in `candidateRaw`.
 * @param {string} needleLower @param {string} candidateRaw */
function findWordBoundaryIndex(needleLower, candidateRaw) {
  const lower = candidateRaw.toLowerCase();
  let index = lower.indexOf(needleLower);
  while (index !== -1) {
    if (isWordBoundary(candidateRaw, index)) return index;
    index = lower.indexOf(needleLower, index + 1);
  }
  return -1;
}

/** Fuzzy-only score (subsequence or typo) in [0, 0.68].
 * @param {string} tokenLower @param {string} candidateRaw @param {boolean} allowWholeSubsequence */
function scoreFuzzyOnly(tokenLower, candidateRaw, allowWholeSubsequence) {
  if (!tokenLower || !candidateRaw) return 0;
  let best = typoScore(tokenLower, candidateRaw);
  if (tokenLower.length >= 2) {
    const words = extractWords(candidateRaw);
    for (const word of words) {
      const s = subsequenceScore(tokenLower, word, false);
      if (s > best) best = s;
    }
    if (allowWholeSubsequence && candidateRaw.length <= 80) {
      const whole = subsequenceScore(tokenLower, candidateRaw, true);
      if (whole > best) best = whole;
    }
  }
  return best;
}

/** Score a single normalized token against a candidate string in [0, 1].
 * Exact (1.0) > Prefix (0.92..0.98) > Word-boundary (0.82..0.90) > Substring (0.70..0.78) > Fuzzy (0.01..0.68).
 * @param {string} tokenLower @param {string} candidateRaw @param {boolean} allowWholeSubsequence */
function scoreToken(tokenLower, candidateRaw, allowWholeSubsequence) {
  const trimmed = candidateRaw.trim();
  if (!trimmed) return 0;
  const lower = trimmed.toLowerCase();
  if (lower === tokenLower) return 1;
  if (lower.startsWith(tokenLower)) {
    return 0.92 + 0.06 * (tokenLower.length / lower.length);
  }
  const boundaryIdx = findWordBoundaryIndex(tokenLower, trimmed);
  if (boundaryIdx !== -1) {
    const positionFactor = 1 - boundaryIdx / lower.length;
    return 0.82 + 0.04 * (tokenLower.length / lower.length) + 0.04 * positionFactor;
  }
  const subIdx = lower.indexOf(tokenLower);
  if (subIdx !== -1) {
    const positionFactor = 1 - subIdx / lower.length;
    return 0.70 + 0.04 * (tokenLower.length / lower.length) + 0.04 * positionFactor;
  }
  return scoreFuzzyOnly(tokenLower, trimmed, allowWholeSubsequence);
}

/** Score a single candidate against a query in [0, 1]. Zero means no match, one means exact match.
 * @param {string} query @param {string} candidate */
export function fuzzyScore(query, candidate) {
  const q = query.trim().toLowerCase();
  const c = candidate.trim();
  if (!q) return 1;
  if (!c) return 0;
  return scoreToken(q, c, true);
}

/** Ranked search score for an item with a primary label and optional secondary fields (scope, keywords, brief, etc.).
 * Returns 0 when unmatched; otherwise returns a positive score in strict disjoint bands:
 * exact (100) > prefix (90..99) > word-boundary (80..89) > substring (70..79) >
 * multi-token primary partial (60..69) > secondary exact/partial (50..65) >
 * multi-token cross-field partial (50..59) > primary fuzzy (35..49) > secondary/multi-token fuzzy (15..34).
 * @param {string} query @param {string} primary @param {string[]} [secondary] */
export function scoreSearchMatch(query, primary, secondary = []) {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const primaryTrimmed = (primary || "").trim();
  const primaryLower = primaryTrimmed.toLowerCase();
  const secondaryTrimmed = secondary.map(s => (s || "").trim()).filter(Boolean);

  // Full-query direct matches on primary label always win the top bands.
  if (primaryLower) {
    if (primaryLower === q) return 100;
    if (primaryLower.startsWith(q)) {
      return 90 + 9 * (q.length / primaryLower.length);
    }
    const boundaryIdx = findWordBoundaryIndex(q, primaryTrimmed);
    if (boundaryIdx !== -1) {
      const pos = 1 - boundaryIdx / primaryLower.length;
      return 80 + 4.5 * (q.length / primaryLower.length) + 4.5 * pos;
    }
    const subIdx = primaryLower.indexOf(q);
    if (subIdx !== -1) {
      const pos = 1 - subIdx / primaryLower.length;
      return 70 + 4.5 * (q.length / primaryLower.length) + 4.5 * pos;
    }
  }

  const tokens = q.split(/\s+/).filter(Boolean);

  if (tokens.length === 1) {
    const token = tokens[0];
    // Secondary exact/prefix/word-boundary/substring
    let bestSecondaryDirect = 0;
    for (const cand of secondaryTrimmed) {
      const s = scoreToken(token, cand, false);
      if (s >= 0.70 && s > bestSecondaryDirect) bestSecondaryDirect = s;
    }
    if (bestSecondaryDirect >= 1) return 65;
    if (bestSecondaryDirect >= 0.92) return 60 + (bestSecondaryDirect - 0.92) / 0.08 * 4;
    if (bestSecondaryDirect >= 0.82) return 55 + (bestSecondaryDirect - 0.82) / 0.08 * 4;
    if (bestSecondaryDirect >= 0.70) return 50 + (bestSecondaryDirect - 0.70) / 0.08 * 4;

    // Fuzzy on primary
    const primaryFuzzy = scoreFuzzyOnly(token, primaryTrimmed, true);
    if (primaryFuzzy > 0) {
      return 35 + (primaryFuzzy / 0.68) * 14;
    }

    // Fuzzy on secondary
    let bestSecondaryFuzzy = 0;
    for (const cand of secondaryTrimmed) {
      const s = scoreFuzzyOnly(token, cand, cand.length <= 80);
      if (s > bestSecondaryFuzzy) bestSecondaryFuzzy = s;
    }
    if (bestSecondaryFuzzy > 0) {
      return 15 + (bestSecondaryFuzzy / 0.68) * 19;
    }
    return 0;
  }

  // Multi-token query: every token must match at least one candidate (out-of-order allowed).
  let allInPrimary = true;
  let allDirect = true;
  let totalWeight = 0;

  for (const token of tokens) {
    const primaryScore = primaryTrimmed ? scoreToken(token, primaryTrimmed, true) : 0;
    let secondaryScore = 0;
    for (const cand of secondaryTrimmed) {
      const s = scoreToken(token, cand, cand.length <= 80);
      if (s > secondaryScore) secondaryScore = s;
    }
    const best = Math.max(primaryScore, secondaryScore);
    if (best === 0) return 0;
    if (primaryScore === 0) allInPrimary = false;
    if (best < 0.70) allDirect = false;
    totalWeight += primaryScore >= secondaryScore ? primaryScore : secondaryScore * 0.9;
  }

  const avg = totalWeight / tokens.length;
  if (allInPrimary && allDirect) return 60 + avg * 9;
  if (allDirect) return 50 + avg * 9;
  if (allInPrimary) return 35 + avg * 14;
  return 15 + avg * 19;
}

/** True when `text` matches `query` (supports partial-token, out-of-order, and fuzzy matching).
 * @param {string} text @param {string} query */
export function matches(text, query) {
  return scoreSearchMatch(query, text) > 0;
}

/** A short time since `at`: "just now", "12 min ago", "3 h ago", then the date.
 * @param {string} at @param {number} [now] */
export function relativeTime(at, now = Date.now()) {
  const time = new Date(at).getTime();
  if (Number.isNaN(time)) return "";
  const minutes = Math.round((now - time) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  return shortDate(at, undefined, new Date(now));
}

/** Who started a conversation, in plain words.
 * @param {string} startedBy @param {string | null | undefined} client */
export function starterLabel(startedBy, client) {
  if (startedBy === "studio") return `You, in ${PRODUCT_NAME}`;
  if (startedBy === "own_agent") return client ? `Your agent (${client})` : "Your agent";
  if (startedBy === "teammate_agent") return client ? `A teammate's agent (${client})` : "A teammate's agent";
  return "An automation";
}

export const SEARCH_KINDS = /** @type {const} */ (["conversation", "thread", "knowledge", "change", "settings"]);
const LABELS = { conversation: "Conversations", thread: "Threads", knowledge: "Knowledge", change: "Changes", settings: "Settings" };

/** Results grouped by kind in a fixed order, at most `perGroup` each.
 * Items with a numeric `score` are ranked highest-first within their group; waiting conversations
 * come first when scores tie or are omitted. Empty groups are left out.
 * @template {{ kind: "conversation" | "thread" | "knowledge" | "change" | "settings"; waiting?: number; score?: number }} R
 * @param {R[]} results @param {number} [perGroup] */
export function groupResults(results, perGroup = 5) {
  return SEARCH_KINDS.map(kind => {
    const items = results
      .filter(result => result.kind === kind)
      .map((item, originalIndex) => ({ item, originalIndex }));

    items.sort((a, b) => {
      const scoreDiff = (b.item.score ?? 0) - (a.item.score ?? 0);
      if (scoreDiff !== 0) return scoreDiff;
      if (kind === "conversation") {
        const waitingDiff = ((b.item.waiting ?? 0) > 0 ? 1 : 0) - ((a.item.waiting ?? 0) > 0 ? 1 : 0);
        if (waitingDiff !== 0) return waitingDiff;
      }
      return a.originalIndex - b.originalIndex;
    });

    return { kind, label: LABELS[kind], items: items.slice(0, perGroup).map(entry => entry.item) };
  }).filter(group => group.items.length > 0);
}
