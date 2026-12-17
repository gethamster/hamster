import test from 'node:test';
import assert from 'node:assert/strict';
import { latencyComparison } from './verdict-measurement.mjs';

const sample = { baseline_ms: 100, candidate_ms: 80, threshold_ratio: 0.9, samples: 20, provenance: 'synthetic' };

test('shows the measured improvement and the required threshold', () => {
  assert.equal(latencyComparison(sample), 'Latency: 100 ms baseline → 80 ms candidate · 20% lower · Required at least 10% lower (ratio ≤ 0.9) · 20 samples · synthetic');
  assert.match(latencyComparison({ ...sample, candidate_ms: 110, threshold_ratio: 1.1 }), /10% higher · Required at most 10% higher/);
  assert.match(latencyComparison({ ...sample, threshold_ratio: 1 }), /Required no increase/);
});

test('never calculates percentages from missing or invalid measurement fields', () => {
  for (const baseline_ms of [undefined, null, 0, -1, NaN, Infinity, 5e-324, '100']) {
    assert.equal(latencyComparison({ ...sample, baseline_ms }), null);
  }
  for (const patch of [{candidate_ms: -1}, {candidate_ms: Infinity}, {threshold_ratio: 0}, {threshold_ratio: NaN}, {samples: 0}, {provenance: 'unknown'}]) {
    assert.equal(latencyComparison({ ...sample, ...patch }), null);
  }
});
