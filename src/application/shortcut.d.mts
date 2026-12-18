export function dragKeyOf(
  event: Pick<KeyboardEvent, "keyCode" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): string;
export function shortcutOf(
  event: Pick<KeyboardEvent, "keyCode" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">,
): string;
