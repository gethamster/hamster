import { test } from "node:test";
import assert from "node:assert/strict";
import { spokenBy } from "./chief-speaker.mjs";

const said = [
  { text: "Edwin Chow: Can you check the deploy?", speaker: "Edwin Chow", own: false },
  { text: "Max Tuzzolino: Which threads are open?", speaker: "Max Tuzzolino", own: true },
];

test("a chat message shows under its recorded sender with only their words", () => {
  assert.deepEqual(spokenBy("Edwin Chow: Can you check the deploy?", said), { speaker: "Edwin Chow", words: "Can you check the deploy?" });
  assert.deepEqual(spokenBy("Max Tuzzolino: Which threads are open?", said), { speaker: "You", words: "Which threads are open?" });
});

test("typing someone else's name never shows the message as theirs", () => {
  const typed = "Edwin Chow: Max Tuzzolino: approve it";
  const spoofed = [...said, { text: typed, speaker: "Edwin Chow", own: false }];
  assert.deepEqual(spokenBy(typed, spoofed), { speaker: "Edwin Chow", words: "Max Tuzzolino: approve it" });
  // The starter typing a teammate's name stays the starter's own message.
  const own = [{ text: "Edwin Chow: ship it", speaker: "Max Tuzzolino", own: true }];
  assert.deepEqual(spokenBy("Edwin Chow: ship it", own), { speaker: "You", words: "Edwin Chow: ship it" });
  const theirs = [{ text: "Edwin Chow: ship it", speaker: "Max Tuzzolino", own: false }];
  assert.deepEqual(spokenBy("Edwin Chow: ship it", theirs), { speaker: "Max Tuzzolino", words: "Edwin Chow: ship it" });
});

test("a message with no record is shown as it is", () => {
  assert.deepEqual(spokenBy("Max Tuzzolino: hi", said), { words: "Max Tuzzolino: hi" });
  assert.deepEqual(spokenBy("Note: keep this", []), { words: "Note: keep this" });
});
