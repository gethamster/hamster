import assert from "node:assert/strict";
import test from "node:test";
import { initials } from "./initials.mjs";

test("initials take the first grapheme cluster of up to two words", () => {
  assert.equal(initials("Aleksandra Wiśniewska-Kowalczyk"), "AW");
  assert.equal(initials("👩🏽\u200d💻 Priya"), "👩🏽\u200d💻P");
  assert.equal(initials("🦊 Fox"), "🦊F");
  assert.equal(initials("Ólafur Darri"), "ÓD");
  assert.equal(initials("Jo"), "J");
  assert.equal(initials("   "), "");
});

test("initials trim whitespace, cap at two words, and uppercase", () => {
  assert.equal(initials("  ada   grace  lovelace  "), "AG");
  assert.equal(initials(""), "");
});
