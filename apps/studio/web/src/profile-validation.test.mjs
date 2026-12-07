import assert from "node:assert/strict";
import test from "node:test";
import { MAX_DISPLAY_NAME_CHARS, validateDisplayName } from "./profile-validation.mjs";

test("validateDisplayName accepts valid names and trims whitespace", () => {
  assert.equal(validateDisplayName("Edwin Chow"), null);
  assert.equal(validateDisplayName("  Edwin Chow  "), null);
  assert.equal(validateDisplayName("é".repeat(MAX_DISPLAY_NAME_CHARS)), null);
});

test("validateDisplayName rejects empty, oversized, control, and angle bracket input", () => {
  assert.equal(validateDisplayName(""), "Enter a display name.");
  assert.equal(validateDisplayName("   "), "Enter a display name.");
  assert.equal(
    validateDisplayName("a".repeat(MAX_DISPLAY_NAME_CHARS + 1)),
    "Display name must be 200 characters or fewer.",
  );
  for (const bad of ["Edwin\nChow", "Edwin\rChow", "Edwin\tChow", "Edwin\0Chow", "Edwin <e@x.com>", "Edwin > Chow"]) {
    assert.equal(
      validateDisplayName(bad),
      "Display name cannot include control characters or angle brackets (< or >).",
      `expected rejection for ${JSON.stringify(bad)}`,
    );
  }
});
