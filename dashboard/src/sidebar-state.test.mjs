import test from "node:test";
import assert from "node:assert/strict";
import {
  readSidebarCollapsed,
  saveSidebarCollapsed,
  shouldCollapseSidebar,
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
test("sidebar requires an intentional leftward drag", () => {
  assert.equal(shouldCollapseSidebar(208, 160), true);
  assert.equal(shouldCollapseSidebar(208, 200), false);
  assert.equal(shouldCollapseSidebar(208, 260), false);
});
