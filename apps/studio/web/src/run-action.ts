import { toast } from '@/components/ui/sonner';
import { isTransientError, userMessage } from './api-errors.mjs';

/**
 * Runs one action and tells how it ended; resolves whether it succeeded. The caller owns any busy state, guard or mounted check.
 * - `toastId`: a button's action. Its failure toasts under this id, which its success dismisses.
 * - `onFormError`: a form's submission. Its rejection stays at the form.
 * - `onUncertain`: says an outcome that may have gone through (`isTransientError`), which then never toasts. Without it, that is told like any failure.
 * - `describe`: words a failure (default `userMessage`); `null` when the screen already shows it, so nothing more is said.
 */
export async function runAction(work: () => Promise<unknown>, { toastId, onFormError, onUncertain, describe = userMessage }: {
  toastId?: string; onFormError?: (message: string) => void; onUncertain?: (message: string) => void;
  describe?: (failure: unknown) => string | null | Promise<string | null>;
} = {}) {
  try { await work(); if (toastId) toast.dismiss(toastId); return true; }
  catch (failure) {
    const message = await describe(failure);
    if (message === null) return false;
    if (onUncertain && isTransientError(failure)) onUncertain(message);
    else if (toastId) toast.error(message, { id: toastId });
    else onFormError?.(message);
    return false;
  }
}
