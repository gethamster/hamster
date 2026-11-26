import { userMessage } from "../api-errors.mjs";
import { runAction } from "../run-action";
import { clearTabCaches } from "../tab-cache.mjs";
import { threadMessages } from "../thread-message-send";

/** Signs out with `logout` (`useAuth`). Every sign-out button shares the toast `auth:sign-out`: a
 * failure toasts there and the next sign-out dismisses it. Signing out again is safe, so an outcome
 * that may have gone through is told like any failure. Resolves whether it signed out. */
export async function signOut(logout: () => Promise<void>) {
  const ok = await runAction(logout, {
    toastId: "auth:sign-out",
    describe: failure => userMessage(failure, "Could not sign out. Try again."),
  }) === "ok";
  // A signed-out tab keeps no copy of what the person read, or of a message of theirs still on its way.
  if (ok) {
    clearTabCaches();
    threadMessages.reset();
  }
  return ok;
}
