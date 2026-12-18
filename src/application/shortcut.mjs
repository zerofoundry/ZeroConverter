// Windows registers virtual key codes, which is what keyCode carries here.
// `key` changes with Alt and `code` ignores the keyboard layout.
function keyName(code) {
  if ((code >= 65 && code <= 90) || (code >= 48 && code <= 57)) return String.fromCharCode(code);
  if (code >= 112 && code <= 123) return "F" + (code - 111);
  return "";
}

/** "Space", a letter, a digit or a function key alone: the key pressed while
 * dragging. Shift, Ctrl and Alt already mean move, copy and shortcut there. */
export function dragKeyOf(event) {
  if (event.ctrlKey || event.altKey || event.shiftKey || event.metaKey) return "";
  if (event.keyCode === 32) return "Space";
  return keyName(event.keyCode);
}

/** "Alt+Q" for a usable combination, otherwise an empty string. */
export function shortcutOf(event) {
  const key = keyName(event.keyCode);
  const plain = !event.ctrlKey && !event.altKey;
  if (!key || event.metaKey || (plain && !/^F\d/.test(key)) || (event.altKey && key === "F4")) return "";
  return [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift", key].filter(Boolean).join("+");
}
