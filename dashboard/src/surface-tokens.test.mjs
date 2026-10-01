import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const css = readFileSync(new URL('./index.css', import.meta.url), 'utf8');
const layers = ['canvas', 'navigation', 'page', 'panel', 'control'];
for (const [selector, direction] of [[':root', 1], ['.dark', -1]]) {
  test(`${selector} surfaces are opaque and ordered by depth`, () => {
    const block = css.slice(css.indexOf(`${selector} {`)).split('}')[0];
    const lightness = layers.map(layer => {
      const value = block.match(new RegExp(`--surface-${layer}:\\s*([^;]+);`))?.[1];
      assert.ok(value, `missing ${layer}`);
      assert.match(value, /^oklch\([\d.]+ 0 0\)$/);
      return Number(value.match(/[\d.]+/)[0]);
    });
    lightness.slice(1).forEach((value, index) => {
      assert.ok((value - lightness[index]) * direction > 0, 'depth must be monotonic');
    });
  });
}
