import test from "node:test";
import assert from "node:assert/strict";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  sidebarWidth,
  sidebarDragWidth,
  sidebarSettledCollapsed,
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
  assert.deepEqual(writes, [["foundry-sidebar", "collapsed"]]);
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
});
test("sidebar follows either drag direction and clamps at both endpoints", () => {
  assert.equal(sidebarWidth(true), 64);
  assert.equal(sidebarWidth(false), 208);
  assert.equal(sidebarDragWidth(64, 100, 150), 114);
  assert.equal(sidebarDragWidth(208, 200, 150), 158);
  assert.equal(sidebarDragWidth(64, 100, -500), 64);
  assert.equal(sidebarDragWidth(208, 100, 900), 208);
});
test("sidebar settles to the nearest endpoint with stable midpoint", () => {
  assert.equal(sidebarSettledCollapsed(100, false), true);
  assert.equal(sidebarSettledCollapsed(160, true), false);
  assert.equal(sidebarSettledCollapsed(136, true), true);
  assert.equal(sidebarSettledCollapsed(136, false), false);
});
