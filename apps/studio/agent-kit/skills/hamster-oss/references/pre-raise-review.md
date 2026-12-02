# Pre-raise diff review

Before pushing and raising a change or pull request, run a fresh-context diff review to catch
real bugs before reviewers or production see them.

## 1. Run a fresh-context subagent review

Spawn a separate subagent (clean context, no prior session history) so the reviewer has no
author confirmation bias. Give it the base ref, the branch diff (`git diff <base>...HEAD`),
and only these instructions:

- **Focus strictly on:**
  - Real bugs and regressions (wrong logic, broken invariants, missing wiring, edge cases).
  - Diff bloat and out-of-scope edits (unintended file changes, stray debug code, unrelated refactors).
  - Security and safety issues (auth/permission bypasses, injection, leaked secrets, unsafe error handling).
- **Ignore** style, formatting, naming preferences, and speculative refactors.
- **Report actionable findings only:** for every issue, give the exact `file:line` location,
  explain the concrete failure mode, and name the **bug class** (for example: unchecked error,
  missing registration, stale cache key) so all sibling instances can be fixed together.
- If no real issues exist, reply with a short clean-diff confirmation.

## 2. Fix by bug class, capped at 2 rounds

- **Round 1:** For each valid finding, fix the reported spot **and** check for sibling
  instances of the same bug class across the diff. Re-run affected checks.
- **Round 2 (only if Round 1 changed code):** Run one more fresh-context review on the
  **incremental diff** of the fixes (`git diff <pre-fix-sha>..HEAD`), not the entire branch
  again.
- **Stop after 2 rounds.** Do not loop endlessly on diminishing returns. If a non-trivial
  question remains, note it on the thread or in the change description.

## Fallback when subagents are unavailable

If this client cannot spawn a subagent, run a focused self-review pass on `git diff <base>...HEAD`
using the same three-point checklist (real bugs/regressions, diff bloat/out-of-scope edits,
security/edge cases), checking for sibling bug-class instances before pushing and raising.
