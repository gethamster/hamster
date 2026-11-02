import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const css = readFileSync(new URL("./index.css", import.meta.url), "utf8");
// Merges every top-level `selector {` block; nested @media overrides are skipped.
function variables(selector) {
  const blocks = css.split(`\n${selector} {`).slice(1).map((block) => block.split("}")[0]);
  return Object.fromEntries(
    blocks.flatMap((source) => [...source.matchAll(/(--[\w-]+):\s*([^;]+);/g)]).map(([, key, value]) => [
      key,
      value.trim(),
    ]),
  );
}
function resolve(name, theme, seen = new Set()) {
  assert.ok(!seen.has(name), `cyclic token ${name}`);
  const value = theme[name];
  assert.ok(value, `missing ${name}`);
  const alias = value.match(/^var\((--[\w-]+)\)$/);
  return alias ? resolve(alias[1], theme, new Set([...seen, name])) : value;
}
const light = variables(":root"),
  dark = { ...light, ...variables(".dark") };
// Approved values from Studio apps/web/styles/shadcn-ui.css. The production
// stylesheet does not depend on a sibling checkout being present.
test("light core colors use Studio stone tokens and its stone-125 soft fill", () => {
  assert.equal(light["--background"], "oklch(0.985 0.001 106.423)");
  assert.equal(light["--foreground"], "oklch(0.147 0.004 49.25)");
  assert.equal(light["--primary"], "oklch(0.268 0.007 34.298)");
  assert.equal(light["--secondary"], "oklch(0.9583 0.0013 77.57)");
  assert.equal(light["--muted-foreground"], "oklch(0.374 0.01 67.558)");
  assert.equal(light["--border"], "oklch(0.923 0.003 48.717)");
  assert.equal(light["--muted"], "var(--secondary)");
  assert.equal(light["--sidebar-accent"], "var(--muted)");
});
test("dark core colors use Studio neutral levels and accent distinction", () => {
  assert.equal(light["--neutral-990"], "oklch(0.191 0 0)");
  assert.equal(light["--neutral-980"], "oklch(0.205 0 0)");
  assert.equal(light["--neutral-970"], "oklch(0.248 0 0)");
  assert.equal(light["--neutral-800"], "oklch(0.27 0 0)");
  assert.equal(dark["--background"], "var(--neutral-990)");
  assert.equal(dark["--card"], "var(--neutral-980)");
  assert.equal(dark["--secondary"], "var(--neutral-800)");
  assert.equal(dark["--accent"], "var(--neutral-980)");
  assert.equal(dark["--border"], "var(--neutral-970)");
});
for (const [name, theme] of [
  ["light", light],
  ["dark", dark],
]) {
  test(`${name} workspace surfaces are opaque and quiet chat matches the page`, () => {
    for (const token of [
      "surface-canvas",
      "surface-navigation",
      "surface-page",
      "surface-panel",
      "surface-control",
      "surface-hover",
      "surface-selected",
      "control-hover",
      "stroke-default",
      "stroke-strong",
    ]) {
      assert.match(
        resolve(`--${token}`, theme),
        /^oklch\([\d.]+ [\d.]+ [\d.]+\)$/,
      );
    }
    assert.equal(
      resolve("--surface-page", theme),
      resolve("--background", theme),
    );
    assert.equal(
      resolve("--surface-navigation", theme),
      resolve("--sidebar", theme),
    );
    assert.equal(resolve("--surface-panel", theme), resolve("--card", theme));
    assert.equal(
      resolve("--surface-control", theme),
      resolve("--popover", theme),
    );
    // No blue focus ring: the ring tokens stay on the neutral strong stroke.
    assert.equal(resolve("--ring", theme), resolve("--stroke-strong", theme));
    assert.equal(resolve("--sidebar-ring", theme), resolve("--stroke-strong", theme));
    assert.notEqual(
      resolve("--foreground", theme),
      resolve("--background", theme),
    );
  });
}
