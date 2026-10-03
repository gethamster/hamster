export function shouldSubmitOnEnter(event, value) {
  return (
    event.key === "Enter" &&
    !event.defaultPrevented &&
    !event.shiftKey &&
    !event.isComposing &&
    event.keyCode !== 229 &&
    value.trim().length > 0
  );
}
