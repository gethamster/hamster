import test from 'node:test';
import assert from 'node:assert/strict';
import { updateFailed } from './update-phase.mjs';

test('a reason is a failure only in a failed phase; a sign-in wait keeps a phase that is not', () => {
  for (const phase of ['failed', 'recovery_required']) assert.equal(updateFailed(phase), true, phase);
  // Both waits set `checked` (`a_wait_returns_a_manual_install_to_checked_with_its_reason`,
  // `a_wait_shows_the_automatic_update_as_checked_and_retries_on_the_next_poll`); `saved` and
  // `ready` are other phases that are not failures.
  for (const phase of ['checked', 'saved', 'ready']) assert.equal(updateFailed(phase), false, phase);
});
