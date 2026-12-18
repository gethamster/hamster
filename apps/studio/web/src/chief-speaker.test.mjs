import { test } from "node:test";
import assert from "node:assert/strict";
import { spokenBy } from "./chief-speaker.mjs";

test("a chat message shows under its sender with only their words", () => {
  const speakers = ["Max Tuzzolino", "Edwin Chow"];
  assert.deepEqual(spokenBy("Edwin Chow: Can you check the deploy?", speakers, "Max Tuzzolino"), { speaker: "Edwin Chow", words: "Can you check the deploy?" });
  assert.deepEqual(spokenBy("Max Tuzzolino: Which threads are open?", speakers, "Max Tuzzolino"), { speaker: "You", words: "Which threads are open?" });
});

test("text that starts with no speaker's name is shown as it is", () => {
  assert.deepEqual(spokenBy("Note: keep this", ["Max Tuzzolino"], undefined), { words: "Note: keep this" });
  assert.deepEqual(spokenBy("Max: hi", [], undefined), { words: "Max: hi" });
});

test("the longest matching name wins", () => {
  assert.equal(spokenBy("Max Tuzzolino: hi", ["Max", "Max Tuzzolino"], undefined).speaker, "Max Tuzzolino");
});
