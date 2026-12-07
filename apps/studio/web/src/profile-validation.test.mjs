import assert from "node:assert/strict";
import test from "node:test";
import { MAX_DISPLAY_NAME_CHARS, safeAccountProfileUrl, validateDisplayName } from "./profile-validation.mjs";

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

test("safeAccountProfileUrl accepts https and loopback http and rejects unsafe URLs", () => {
  assert.equal(
    safeAccountProfileUrl("https://account.example.test/settings/profile"),
    "https://account.example.test/settings/profile",
  );
  assert.equal(
    safeAccountProfileUrl("http://127.0.0.1:18400/settings/profile"),
    "http://127.0.0.1:18400/settings/profile",
  );
  assert.equal(
    safeAccountProfileUrl("http://localhost:18400/settings/profile"),
    "http://localhost:18400/settings/profile",
  );
  for (const bad of ["", "   ", null, undefined, "javascript:alert(1)", "http://insecure.example.test/settings/profile", "not-a-url"]) {
    assert.equal(safeAccountProfileUrl(bad), null, `expected null for ${JSON.stringify(bad)}`);
  }
});
