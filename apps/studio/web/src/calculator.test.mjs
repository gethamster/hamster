import test from "node:test";
import assert from "node:assert/strict";
import { calculatorInput, initialCalculator } from "./calculator-state.mjs";
const run = (...keys) => keys.reduce(calculatorInput, initialCalculator());
test("calculator performs four operations and consecutive calculations", () => {
  assert.equal(run("1", "2", "+", "7", "=").display, "19");
  assert.equal(run("8", "-", "9", "=").display, "-1");
  assert.equal(run("6", "×", "7", "=").display, "42");
  assert.equal(run("8", "÷", "2", "=", "+", "3", "=").display, "7");
});
test("calculator handles decimal input, replacement operators, clear and errors", () => {
  assert.equal(run(".", "1", ".", "+", ".", "2", "=").display, "0.3");
  assert.equal(run("9", "+", "×", "2", "=").display, "18");
  assert.equal(run("9", "÷", "0", "=").display, "Error");
  assert.equal(run("9", "÷", "0", "=", "3").display, "3");
  assert.deepEqual(run("7", "+", "2", "C"), initialCalculator());
  assert.equal(run("2", "+", "3", "=", "=").display, "5");
  assert.equal(run("2", "+", "3", "=", "4").display, "4");
  const before = initialCalculator();
  calculatorInput(before, "9");
  assert.equal(before.display, "0");
  assert.equal(run("x").display, "0");
});
