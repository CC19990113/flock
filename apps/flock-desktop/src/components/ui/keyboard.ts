import type { KeyboardEvent } from "react";

export function composing(event: globalThis.KeyboardEvent) {
  return event.isComposing || event.keyCode === 229;
}

export function ignoreKey(event: KeyboardEvent) {
  return event.defaultPrevented || composing(event.nativeEvent);
}

// Leave native activation (including Space on keyup) to the button.
export function guardActivation(event: KeyboardEvent) {
  if (event.defaultPrevented) return;
  if ((event.key === "Enter" || event.key === " ") && (event.repeat || composing(event.nativeEvent))) {
    event.preventDefault();
  }
}

export function guardButtonActivation(event: KeyboardEvent) {
  if ((event.target as Element).closest("button")) guardActivation(event);
}

export function listIndex(key: string, current: number, length: number) {
  switch (key) {
    case "Home": return 0;
    case "End": return length - 1;
    case "ArrowUp": return (current + length - 1) % length;
    case "ArrowDown": return (current + 1) % length;
    default: return undefined;
  }
}
