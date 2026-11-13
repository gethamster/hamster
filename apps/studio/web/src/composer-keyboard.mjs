export function shouldSubmitOnEnter(event, value, stopAvailable = false) {
  return (
    event.key === "Enter" &&
    !stopAvailable &&
    !event.defaultPrevented &&
    !event.shiftKey &&
    !event.isComposing &&
    event.keyCode !== 229 &&
    value.trim().length > 0
  );
}
