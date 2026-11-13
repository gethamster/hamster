import { toast } from '@/components/ui/sonner';
import { isTransientError, userMessage } from './api-errors.mjs';

/** How an action ended: it succeeded, it failed, or it may have gone through (`isTransientError`). */
export type ActionOutcome = 'ok' | 'failed' | 'uncertain';
export type RunActionOptions = {
  toastId?: string; onFormError?: (message: string) => void; onUncertain?: (message: string) => void;
  describe?: (failure: unknown) => string | null | Promise<string | null>;
  success?: { id: string; message: () => string | null };
};

/**
 * Runs one action and tells how it ended; resolves its outcome. The caller owns any busy state, guard or mounted check.
 * - `toastId`: a button's action. Its failure toasts under this id, which its success dismisses.
 * - `onFormError`: a form's submission. Its rejection stays at the form.
 * - `onUncertain`: says an outcome that may have gone through (`isTransientError`), which then never toasts. Without it, that is told like any failure.
 * - `describe`: words a failure (default `userMessage`); `null` when the screen already shows it, so nothing more is said.
 * - `success`: a success the screen does not show, toasted under its own id (`message` after the work; `null` says nothing).
 *   Sonner applies the dismissal of `toastId` a frame later to every toast with that id, so the success cannot share it.
 */
export async function runAction(work: () => Promise<unknown>, { toastId, onFormError, onUncertain, describe = userMessage, success }: RunActionOptions = {}): Promise<ActionOutcome> {
  try {
    await work();
    if (toastId) toast.dismiss(toastId);
    const said = success && success.message();
    if (success && said) toast.success(said, { id: success.id });
    return 'ok';
  } catch (failure) {
    const uncertain = isTransientError(failure);
    const message = await describe(failure);
    if (message !== null) {
      if (onUncertain && uncertain) onUncertain(message);
      else if (toastId) toast.error(message, { id: toastId });
      else onFormError?.(message);
    }
    return uncertain ? 'uncertain' : 'failed';
  }
}

/** A preference written to this browser's storage: a failed write toasts under `toastId`, and the
 * next good write dismisses it. */
export function preferenceSaved(saved: boolean, toastId: string, message: string) {
  if (saved) toast.dismiss(toastId);
  else toast.error(message, { id: toastId });
}

/** The reload after a person's saved change failed, so the screen may be out of date. One sentence on every surface, with
 * the server's sentence as its description (`apps/studio/AGENTS.md`). `subject` names what was not loaded. */
export function reloadWarning(subject: string, toastId: string, failure: unknown) {
  toast.warning(`Changes saved, but the latest ${subject} could not be loaded. Refresh the page.`, { id: toastId, description: userMessage(failure) });
}
