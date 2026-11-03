// Formats a wait time for people. `ms` is the one npm dependency.
const ms = require("ms");

function describeWait(milliseconds) {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) {
    throw new RangeError("wait must be a finite, non-negative number of milliseconds");
  }
  return `ready in ${ms(milliseconds, { long: true })}`;
}

module.exports = { describeWait };
