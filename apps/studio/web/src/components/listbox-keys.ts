import type { KeyboardEvent } from "react";
import { isInputMethodKey } from "./input-method.mjs";

/** Keyboard for a composer's suggestion listbox (thread commands, mentions):
 * arrows wrap the active option, Enter (and Tab when `chooseOnTab`) picks it,
 * Escape dismisses. IME composition is left alone. Returns whether it handled the key. */
export function handleListboxKey(
  event: KeyboardEvent,
  { count, active, onActive, onChoose, onDismiss, chooseOnTab = false }: {
    count: number;
    active: number;
    onActive: (index: number) => void;
    onChoose: (index: number) => void;
    onDismiss: () => void;
    chooseOnTab?: boolean;
  },
) {
  if (!count || isInputMethodKey(event.nativeEvent)) return false;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    onActive((active + (event.key === "ArrowDown" ? 1 : count - 1)) % count);
  } else if (!event.shiftKey && (event.key === "Enter" || (chooseOnTab && event.key === "Tab"))) {
    onChoose(active);
  } else if (event.key === "Escape") {
    onDismiss();
  } else return false;
  event.preventDefault();
  return true;
}
