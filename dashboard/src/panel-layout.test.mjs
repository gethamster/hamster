import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileOrder,
  movePanel,
  loadPanelOrder,
  savePanelOrder,
} from "./panel-layout.mjs";
test("reconcile keeps saved order, drops removed IDs and appends new panels", () => {
  assert.deepEqual(reconcileOrder(["b", "old", "b", "a"], ["a", "b", "c"]), [
    "b",
    "a",
    "c",
  ]);
  assert.deepEqual(reconcileOrder(null, ["a", "b"]), ["a", "b"]);
});
test("moves a panel and leaves input immutable; missing IDs are harmless", () => {
  const source = ["a", "b", "c"];
  assert.deepEqual(movePanel(source, "c", "a"), ["c", "a", "b"]);
  assert.deepEqual(movePanel(source, "a", "c"), ["b", "c", "a"]);
  assert.deepEqual(movePanel(source, "z", "c"), source);
  assert.deepEqual(source, ["a", "b", "c"]);
});
test("saved orders are scoped, validated and failure safe", () => {
  const values = new Map();
  const storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, v) => values.set(key, v),
  };
  assert.equal(savePanelOrder(storage, "thread:a", ["b", "a"]), true);
  assert.deepEqual(loadPanelOrder(storage, "thread:a", ["a", "b", "c"]), [
    "b",
    "a",
    "c",
  ]);
  assert.deepEqual(loadPanelOrder(storage, "thread:b", ["a", "b"]), ["a", "b"]);
  for (const bad of ["null", "{}", '["a",7]', "not json"]) {
    storage.setItem("foundry:panels:v1:thread:a", bad);
    assert.deepEqual(loadPanelOrder(storage, "thread:a", ["a", "b"]), [
      "a",
      "b",
    ]);
  }
  assert.equal(
    savePanelOrder(
      {
        setItem() {
          throw Error();
        },
      },
      "a",
      ["a"],
    ),
    false,
  );
  assert.deepEqual(
    loadPanelOrder(
      {
        getItem() {
          throw Error();
        },
      },
      "a",
      ["a"],
    ),
    ["a"],
  );
});
