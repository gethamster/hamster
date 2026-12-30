/** Whether a key press belongs to an input method, such as one for Japanese or Chinese. Safari ends the composition
 * before it sends the key that ended it, so there only key code 229 says so. */
export function isInputMethodKey(event) {
  return Boolean(event.isComposing) || event.keyCode === 229;
}
