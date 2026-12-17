/** Format a latency comparison only when every value needed to interpret it is valid. */
export function latencyComparison(value) {
  if (!value || typeof value !== 'object') return null;
  const { baseline_ms: baseline, candidate_ms: candidate, threshold_ratio: threshold, samples, provenance } = value;
  if (typeof baseline !== 'number' || !Number.isFinite(baseline) || baseline <= 0 || baseline > 1e12 ||
      typeof candidate !== 'number' || !Number.isFinite(candidate) || candidate < 0 || candidate > 1e12 ||
      typeof threshold !== 'number' || !Number.isFinite(threshold) || threshold <= 0 || threshold > 1e6 ||
      !Number.isInteger(samples) || samples < 1 || samples > 1_000_000 ||
      !['synthetic', 'benchmark'].includes(provenance)) return null;
  const difference = 1 - candidate / baseline;
  if (!Number.isFinite(difference) || !Number.isFinite(difference * 100)) return null;
  const percent = (n) => Number(Math.abs(n * 100).toPrecision(6));
  const required = 1 - threshold;
  const requirement = required > 0 ? `Required at least ${percent(required)}% lower`
    : required < 0 ? `Required at most ${percent(required)}% higher`
    : 'Required no increase';
  return `Latency: ${baseline} ms baseline → ${candidate} ms candidate · ${percent(difference)}% ${difference >= 0 ? 'lower' : 'higher'} · ${requirement} (ratio ≤ ${threshold}) · ${samples} samples · ${provenance}`;
}
