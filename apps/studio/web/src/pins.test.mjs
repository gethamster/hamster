import test from "node:test";
import assert from "node:assert/strict";
import { decodePins, togglePin, pinKey, loadPins, savePins } from "./pins.mjs";
const thread = {
  section: "Threads",
  threadId: "TH-1",
  id: "TH-1",
  title: "One",
};
test("pins toggle immutably and distinguish record targets", () => {
  const pins = togglePin([], thread);
  assert.equal(pins.length, 1);
  assert.deepEqual(togglePin(pins, thread), []);
  assert.equal(pins.length, 1);
  assert.notEqual(pinKey(thread), pinKey({ ...thread, section: "Artifacts" }));
});
test("validated pins preserve exact targets and reject malformed storage", () => {
  const artifact = {
    section: "Artifacts",
    threadId: "TH-1",
    id: "artifact-1",
    title: "Brief",
  };
  assert.deepEqual(decodePins(JSON.stringify([thread, artifact])), [
    thread,
    artifact,
  ]);
  for (const value of [
    "oops",
    "{}",
    JSON.stringify([{ ...thread, section: "Bogus" }]),
    JSON.stringify([thread, thread]),
  ])
    assert.equal(decodePins(value), null);
});
test("storage failure is safe and corrupt pins are not overwritten", () => {
  const storage = {
    getItem: () => "{bad",
    setItem: () => assert.fail("must preserve corrupt pins"),
  };
  assert.deepEqual(loadPins(storage), { pins: [], blocked: true });
  assert.equal(savePins(storage, [thread]), false);
  assert.deepEqual(
    loadPins({
      getItem() {
        throw Error();
      },
    }),
    { pins: [], blocked: true },
  );
});

test("valid storage round trips and refuses invalid writes", () => {
  let raw = null;
  const storage = {
    getItem: () => raw,
    setItem: (_key, value) => {
      raw = value;
    },
  };
  assert.deepEqual(loadPins(storage), { pins: [], blocked: false });
  assert.equal(savePins(storage, [thread]), true);
  assert.deepEqual(loadPins(storage), { pins: [thread], blocked: false });
  assert.equal(savePins(storage, [{}]), false);
  assert.deepEqual(loadPins(storage), { pins: [thread], blocked: false });
  assert.equal(
    savePins(
      {
        getItem() {
          throw Error();
        },
      },
      [],
    ),
    false,
  );
});

test("pin limits and invalid target identity cannot enter persistent state", () => {
  assert.throws(() => togglePin([], { ...thread, id: "different" }));
  const pins = Array.from({ length: 200 }, (_, i) => ({
    ...thread,
    id: `TH-${i}`,
    threadId: `TH-${i}`,
  }));
  assert.throws(() =>
    togglePin(pins, { ...thread, id: "extra", threadId: "extra" }),
  );
  assert.equal(decodePins(JSON.stringify([{ ...thread, title: "" }])), null);
});
