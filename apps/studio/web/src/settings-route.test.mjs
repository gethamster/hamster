import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { transformWithOxc } from "vite";

async function loadSettingsRoute() {
  const sourceUrl = new URL("./settings-route.ts", import.meta.url);
  const source = readFileSync(sourceUrl, "utf8");
  const { code } = await transformWithOxc(source, "settings-route.ts", { lang: "ts" });
  const navUrl = new URL("./navigation.mjs", import.meta.url).href;
  const rewritten = code.replace(/"\.\/navigation\.mjs"/g, JSON.stringify(navUrl));
  return import(`data:text/javascript;base64,${Buffer.from(rewritten).toString("base64")}`);
}

test("settingsTabFromHash parses ?tab=models and ?tab=connections from Settings hashes", async () => {
  const { settingsPageFromHash, settingsTabFromHash } = await loadSettingsRoute();

  assert.equal(settingsPageFromHash("#settings/instance-inference?tab=models"), "instance-inference");
  assert.equal(settingsTabFromHash("#settings/instance-inference?tab=models"), "models");
  assert.equal(settingsTabFromHash("#settings/personal-inference?tab=connections"), "connections");
  assert.equal(settingsTabFromHash("#settings/personal-inference?foo=1&tab=models"), "models");

  assert.equal(settingsTabFromHash("#settings/instance-inference"), null);
  assert.equal(settingsTabFromHash("#settings/instance-inference?tab=other"), null);
  assert.equal(settingsTabFromHash("#thread=123?tab=models"), null);
  assert.equal(settingsTabFromHash(""), null);
});

test("settingsMemberFromHash reads the person an Access link names", async () => {
  const { settingsMemberFromHash } = await loadSettingsRoute();
  const id = "0b9e1f2a-3c4d-4e5f-8a9b-0c1d2e3f4a5b";

  assert.equal(settingsMemberFromHash(`#settings/projects/p1/access?member=${id}`), id);
  assert.equal(settingsMemberFromHash("#settings/projects/p1/access"), null);
  assert.equal(settingsMemberFromHash(`#settings/projects/p1/source?member=${id}`), null);
  assert.equal(settingsMemberFromHash("#settings/projects/p1/access?member=nobody"), null);
});

test("settingsApplicationFromHash reads the application a Telemetry link asks to add", async () => {
  const { settingsApplicationFromHash } = await loadSettingsRoute();

  assert.deepEqual(settingsApplicationFromHash("#settings/projects/p1/telemetry?add=shop-worker&environment=production"), { name: "shop-worker", environment: "production" });
  assert.deepEqual(settingsApplicationFromHash("#settings/projects/p1/telemetry?add=shop+worker"), { name: "shop worker", environment: "" });
  assert.deepEqual(settingsApplicationFromHash("#settings/projects/p1/telemetry?add="), { name: "", environment: "" });
  assert.equal(settingsApplicationFromHash("#settings/projects/p1/telemetry"), null);
  assert.equal(settingsApplicationFromHash("#settings/projects/p1/access?add=shop-worker"), null);
});
