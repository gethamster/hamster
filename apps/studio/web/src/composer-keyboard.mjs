import { isInputMethodKey } from "./components/input-method.mjs";

export function shouldSubmitOnEnter(event, value) {
  return (
    event.key === "Enter" &&
    !event.defaultPrevented &&
    !event.shiftKey &&
    !isInputMethodKey(event) &&
    value.trim().length > 0
  );
}
