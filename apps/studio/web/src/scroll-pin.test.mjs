import test from "node:test";
import assert from "node:assert/strict";
import { PIN_OFFSET_PX, isNearBottom } from "./scroll-pin.mjs";

test("a reader within the pin offset of the bottom follows new messages", () => {
  const at = (scrollTop) => ({ scrollHeight: 2000, clientHeight: 500, scrollTop });
  assert.equal(isNearBottom(at(1500)), true);
  assert.equal(isNearBottom(at(1500 - PIN_OFFSET_PX + 1)), true);
  assert.equal(isNearBottom(at(1500 - PIN_OFFSET_PX)), false);
  assert.equal(isNearBottom(at(0)), false);
  assert.equal(isNearBottom({ scrollHeight: 300, clientHeight: 500, scrollTop: 0 }), true);
});
