import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import test from "node:test";

// The Studio image builds the web app from `apps/studio/web` alone. A file the app imports
// from outside that directory exists only if the Dockerfile copies it. Twice (9 and 10
// November 2026) a new eval document passed every local check and failed the image build.
test("the Studio image copies every file the web app imports from outside its directory", () => {
  const dockerfile = readFileSync(new URL("../../Dockerfile", import.meta.url), "utf8");
  const copied = [...dockerfile.matchAll(/^COPY apps\/studio\/(\S+) \/src\/(\S+)$/gm)].map(([, from]) =>
    new RegExp(`^${from.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, "[^/]*")}(/|$)`));
  const outside = readdirSync(new URL(".", import.meta.url), { recursive: true })
    .filter(file => /\.(tsx?|mjs)$/.test(file) && !file.includes(".test.") && file.split("/").length === 1)
    .flatMap(file => [...readFileSync(new URL(file, import.meta.url), "utf8").matchAll(/from "\.\.\/\.\.\/([^"?]+)(?:\?raw)?"/g)]
      .map(([, path]) => ({ file, path })));
  assert.ok(outside.length >= 4, "the eval documents are imported from outside the web directory");
  for (const { file, path } of outside) {
    assert.ok(existsSync(new URL(`../../${path}`, import.meta.url)), `${file}: ${path} exists`);
    assert.ok(copied.some(pattern => pattern.test(path)), `${file}: the Studio Dockerfile does not copy apps/studio/${path}`);
  }
});
