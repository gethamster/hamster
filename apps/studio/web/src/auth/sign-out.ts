import { userMessage } from "../api-errors.mjs";
import { runAction } from "../run-action";

/** Signs out with `logout` (`useAuth`). Every sign-out button shares the toast `auth:sign-out`: a
 * failure toasts there and the next sign-out dismisses it. Signing out again is safe, so an outcome
 * that may have gone through is told like any failure. Resolves whether it signed out. */
export async function signOut(logout: () => Promise<void>) {
  return await runAction(logout, {
    toastId: "auth:sign-out",
    describe: failure => userMessage(failure, "Could not sign out. Try again."),
  }) === "ok";
}
