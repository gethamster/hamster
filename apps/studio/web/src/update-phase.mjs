// The updater's Settings status carries one reason, `error`. In a failed phase it says why
// the update failed. In any other phase the updater is waiting, as for a provider sign-in
// pending in Studio (`host_update/settings.rs`), and the reason is information, not a failure.

const FAILED = new Set(['failed', 'recovery_required']);

/** Whether `phase` is one in which the status's reason reports a failure. */
export function updateFailed(phase) {
  return FAILED.has(phase);
}
