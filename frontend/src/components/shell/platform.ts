/** Platform helpers for shortcut hints. */

export const isMac: boolean =
  typeof navigator !== 'undefined' && /mac|iphone|ipad|ipod/i.test(navigator.platform || navigator.userAgent);

/** Label for the primary modifier: ⌘ on Apple platforms, Ctrl elsewhere. */
export const modKey: string = isMac ? '⌘' : 'Ctrl';

/** True when the event carries the platform's primary modifier (and no others). */
export function isModEvent(event: KeyboardEvent): boolean {
  const mod = isMac ? event.metaKey : event.ctrlKey;
  return mod && !event.altKey && !event.shiftKey;
}

/** True when focus sits in a text field, so plain-key shortcuts must not fire. */
export function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    target instanceof HTMLInputElement ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement
  );
}
