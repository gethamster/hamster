import test from "node:test";
import assert from "node:assert/strict";
import * as helpers from "./scroll-pin.mjs";
import { PIN_OFFSET_PX, isNearBottom } from "./scroll-pin.mjs";

test("a reader within the pin offset of the bottom follows new messages", () => {
  const at = (scrollTop) => ({ scrollHeight: 2000, clientHeight: 500, scrollTop });
  assert.equal(isNearBottom(at(1500)), true);
  assert.equal(isNearBottom(at(1500 - PIN_OFFSET_PX + 1)), true);
  assert.equal(isNearBottom(at(1500 - PIN_OFFSET_PX)), false);
  assert.equal(isNearBottom(at(0)), false);
  assert.equal(isNearBottom({ scrollHeight: 300, clientHeight: 500, scrollTop: 0 }), true);
});

test("wheel up, touch and up keys release the pin; scrolling down does not", () => {
  const { isScrollUpIntent } = helpers;
  assert.equal(isScrollUpIntent({ type: "wheel", deltaY: -4 }), true);
  assert.equal(isScrollUpIntent({ type: "wheel", deltaY: 4 }), false);
  assert.equal(isScrollUpIntent({ type: "touchmove" }), true);
  for (const key of ["ArrowUp", "PageUp", "Home"]) assert.equal(isScrollUpIntent({ type: "keydown", key }), true);
  assert.equal(isScrollUpIntent({ type: "keydown", key: " ", shiftKey: true }), true);
  assert.equal(isScrollUpIntent({ type: "keydown", key: "ArrowDown" }), false);
  assert.equal(isScrollUpIntent({ type: "keydown", key: " " }), false);
});

test("moving up lets go of the latest, reaching the bottom takes it back, a shrink keeps it", () => {
  const { followsAfterScroll } = helpers;
  const at = (scrollTop, scrollHeight = 2000) => ({ scrollHeight, clientHeight: 500, scrollTop });
  // A small nudge up near the bottom still lets go: the reader asked to read up.
  assert.equal(followsAfterScroll(true, 1500, at(1480)), false);
  // Back at the bottom it follows again.
  assert.equal(followsAfterScroll(false, 1200, at(1500)), true);
  // Partway down, still away: it keeps what it was.
  assert.equal(followsAfterScroll(false, 800, at(1000)), false);
  assert.equal(followsAfterScroll(true, 800, at(1000)), true);
  // The content shrank and the browser clamped the offset to the new bottom.
  assert.equal(followsAfterScroll(true, 1500, at(1300, 1800)), true);
});
