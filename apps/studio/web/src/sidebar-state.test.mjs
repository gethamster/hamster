import test from "node:test";
import assert from "node:assert/strict";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  sidebarWidth,
  sidebarDragWidth,
  sidebarPointerOutcome,
} from "./sidebar-state.mjs";

test("sidebar defaults open and reads only a valid saved preference", () => {
  for (const value of [null, "true", "{}", "broken"])
    assert.equal(readSidebarCollapsed({ getItem: () => value }), false);
  assert.equal(readSidebarCollapsed({ getItem: () => "collapsed" }), true);
  assert.equal(
    readSidebarCollapsed({
      getItem: () => {
        throw Error("blocked");
      },
    }),
    false,
  );
});
test("sidebar saves its preference independently and survives unavailable storage", () => {
  const writes = [];
  assert.equal(
    saveSidebarCollapsed({ setItem: (...args) => writes.push(args) }, true),
    true,
  );
  assert.deepEqual(writes, [["studio-sidebar", "collapsed"]]);
  assert.equal(
    saveSidebarCollapsed(
      {
        setItem: () => {
          throw Error("full");
        },
      },
      false,
    ),
    false,
  );
  const blocked = () => { throw new Error("SecurityError"); };
  assert.equal(saveSidebarCollapsed(blocked, true), false, "a storage getter that throws is a failed write");
  assert.equal(readSidebarCollapsed(blocked), false);
});
test("sidebar follows either drag direction and clamps at both endpoints", () => {
  assert.equal(sidebarWidth(true), 64);
  assert.equal(sidebarWidth(false), 218);
  assert.equal(sidebarDragWidth(64, 100, 150), 114);
  assert.equal(sidebarDragWidth(218, 200, 150), 168);
  assert.equal(sidebarDragWidth(64, 100, -500), 64);
  assert.equal(sidebarDragWidth(218, 100, 900), 218);
});
test("sidebar toggles for a click or small pointer jitter", () => {
  assert.equal(sidebarPointerOutcome(false, 0, 0), true);
  assert.equal(sidebarPointerOutcome(true, 3, 3), false);
});
test("sidebar toggles after a short intentional directional drag", () => {
  assert.equal(sidebarPointerOutcome(false, -20, 20), true);
  assert.equal(sidebarPointerOutcome(true, 20, 20), false);
  assert.equal(sidebarPointerOutcome(false, -19, 19), false);
  assert.equal(sidebarPointerOutcome(true, 19, 19), true);
});
test("wrong direction and returned drags do not behave as clicks", () => {
  assert.equal(sidebarPointerOutcome(false, 30, 30), false);
  assert.equal(sidebarPointerOutcome(true, -30, 30), true);
  assert.equal(sidebarPointerOutcome(false, 0, 30), false);
  assert.equal(sidebarPointerOutcome(true, 0, 30), true);
});
