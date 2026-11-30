import { useEffect, useRef, type RefObject } from "react";

/**
 * Focus trap for overlay dialogs: focus moves in on open, Tab cycles
 * inside the container, Escape dismisses, and focus returns to whatever
 * held it before the overlay opened. One implementation, every modal —
 * `aria-modal` is a promise to assistive tech, and this hook is what
 * keeps it (a modal that declares containment but lets Tab walk through
 * to the background is the defect this exists for).
 *
 * Usage: give the overlay container a ref, call
 * `useFocusTrap(ref, open, onClose, initial?)` from inside it, and leave
 * the rest to the hook. `initial` names the control focus should land on
 * when it differs from the first focusable (a search field above the
 * controls, a primary input); without it the first focusable — or the
 * container itself when there are none (a scrim-only overlay) — takes
 * focus.
 */
export function useFocusTrap(
  container: RefObject<HTMLElement | null>,
  active: boolean,
  onClose: () => void,
  initial?: RefObject<HTMLElement | null>,
): void {
  // The latest close callback, read through the keydown closure: the
  // parent re-creates its handler every render, and re-running this
  // effect for it would refocus and re-stash on every keystroke.
  const closeRef = useRef(onClose);
  // Synced in an effect, not during render: writing a ref while rendering is
  // exactly the pattern the React Compiler rules reject. The first effect runs
  // before the trap effect below, so the keydown closure never reads a stale
  // callback on the commit that mounts it.
  useEffect(() => {
    closeRef.current = onClose;
  });

  useEffect(() => {
    if (!active) return;
    const root = container.current;
    if (!root) return;

    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;

    const focusables = (): HTMLElement[] =>
      Array.from(
        root.querySelectorAll<HTMLElement>(
          'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      ).filter((el) => el.offsetParent !== null || el === document.activeElement);

    // Move focus in: the named initial control when given, else the
    // first focusable, else the container itself (scrim-only overlays).
    if (initial?.current) {
      initial.current.focus();
    } else {
      const targets = focusables();
      (targets[0] ?? root).focus();
    }

    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        closeRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusables();
      if (items.length === 0) {
        // Nothing focusable inside: keep Tab on the container.
        event.preventDefault();
        root.focus();
        return;
      }
      const first = items[0]!;
      const last = items[items.length - 1]!;
      const current = document.activeElement;
      if (event.shiftKey) {
        if (current === first || current === root || !root.contains(current)) {
          event.preventDefault();
          last.focus();
        }
      } else if (current === last || current === root || !root.contains(current)) {
        event.preventDefault();
        first.focus();
      }
    };

    root.addEventListener("keydown", onKey);
    return () => {
      root.removeEventListener("keydown", onKey);
      previous?.focus();
    };
  }, [active, container, initial]);
}
