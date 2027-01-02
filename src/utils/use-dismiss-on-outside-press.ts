"use client";

import { useEffect, useRef, useState } from "react";
import type { RefObject } from "react";

/**
 * React Aria's `Popover` couples "non-modal" with "not dismissable on
 * outside interaction" — `isNonModal` (which we set to avoid the scroll
 * lock / focus trap that comes with a modal popover) also silently disables
 * its built-in outside-click-to-close behavior. This restores just that
 * piece manually: closes when a pointerdown lands outside every given ref
 * (typically the trigger + the popover's own content).
 */
export function useDismissOnOutsidePress(
  isOpen: boolean,
  onDismiss: () => void,
  refs: RefObject<HTMLElement | null>[],
) {
  // Call sites pass fresh `() => setIsOpen(false)` closures and fresh
  // `[triggerRef, popoverRef]` arrays every render — keep the latest values
  // in a ref so the listener below attaches/detaches only when `isOpen`
  // actually changes, not on every render while open.
  const latestRef = useRef({ onDismiss, refs });
  useEffect(() => {
    latestRef.current = { onDismiss, refs };
  });

  useEffect(() => {
    if (!isOpen) return;

    const handlePointerDown = (event: PointerEvent) => {
      const { onDismiss, refs } = latestRef.current;
      const target = event.target as Node;
      if (refs.some((ref) => ref.current?.contains(target))) return;
      onDismiss();
    };

    document.addEventListener("pointerdown", handlePointerDown, true);
    return () => document.removeEventListener("pointerdown", handlePointerDown, true);
  }, [isOpen]);
}

function watchTriggerPress(trigger: HTMLElement, pointerId: number) {
  const controller = new AbortController();
  const options = { capture: true, signal: controller.signal };
  const reset = () => controller.abort();
  let released = false;

  // A second contact elsewhere must not end this press. After release, a
  // fresh tap on the trigger may have a different pointerId.
  document.addEventListener("pointerdown", (next) => {
    if (next.pointerId === pointerId || (released && trigger.contains(next.target as Node))) reset();
  }, options);
  document.addEventListener("pointercancel", (cancel) => {
    if (cancel.pointerId === pointerId) reset();
  }, options);
  document.addEventListener("pointerup", (up) => {
    if (up.pointerId !== pointerId) return;
    released = true;
    if (!trigger.contains(up.target as Node)) reset();
  }, options);
  trigger.addEventListener("keydown", (event) => {
    if (event.target !== trigger || event.isComposing || event.repeat) return;
    const openList = trigger.getAttribute("aria-haspopup") === "listbox"
      && (event.key === "ArrowDown" || event.key === "ArrowUp");
    if (event.key === "Enter" || event.key === " " || openList) reset();
  }, options);
  trigger.addEventListener("click", () => {
    // Touch compatibility clicks can arrive in a later task without the
    // original pointerId. Let React handle the click before cleanup.
    const timer = window.setTimeout(reset, 0);
    controller.signal.addEventListener("abort", () => clearTimeout(timer), { once: true });
  }, options);
  return controller;
}

/**
 * Companion fix for the same `isNonModal` popovers: pressing the trigger
 * while the popover is open should close it (toggle), but React Aria fires
 * `onOpenChange(false)` immediately followed by `onOpenChange(true)` within
 * the same press, so the popover never actually closes.
 *
 * This watches for a pointerdown on the trigger while open and swallows the
 * spurious reopen that follows. Wire the returned guard into the component's
 * `onOpenChange`:
 *
 *   const allowOpenChange = useTriggerToggle(isOpen, triggerRef);
 *   <AriaSelect onOpenChange={(o) => allowOpenChange(o) && setIsOpen(o)} …
 */
export function useTriggerToggle(
  isOpen: boolean,
  triggerRef: RefObject<HTMLElement | null>,
) {
  // Blur can commit a close on mousedown, before React Aria handles click.
  // Keep this one press alive across that render, regardless of hold time.
  const press = useRef<AbortController | null>(null);
  useEffect(() => () => press.current?.abort(), []);

  useEffect(() => {
    if (!isOpen) return;

    // A dialog reused during exit misses its mount autofocus. Keep focus
    // inside it for Esc, without overriding a child or Select's listbox.
    const trigger = triggerRef.current;
    const id = trigger?.getAttribute("aria-controls");
    if (id && document.activeElement === trigger) {
      const panel = document.getElementById(id);
      if (panel?.getAttribute("role") === "dialog") panel.focus({ preventScroll: true });
    }

    const handlePointerDown = (event: PointerEvent) => {
      const button = triggerRef.current;
      if (event.button !== 0 || event.isPrimary === false || !button?.contains(event.target as Node)) return;
      press.current?.abort();
      press.current = watchTriggerPress(button, event.pointerId);
    };

    document.addEventListener("pointerdown", handlePointerDown, true);
    return () => document.removeEventListener("pointerdown", handlePointerDown, true);
  }, [isOpen, triggerRef]);

  return (next: boolean) => {
    if (!next || !press.current || press.current.signal.aborted) return true;
    press.current.abort();
    return false;
  };
}

/**
 * The five-piece boilerplate every non-modal popover in the app repeats:
 * open state, trigger + popover refs, outside-press dismissal, and the
 * trigger-press toggle guard (see the two hooks above). `setOpen` is the
 * guarded setter to hand to `AriaDialogTrigger.onOpenChange` — it returns
 * false when the change was a spurious reopen that got swallowed, so call
 * sites with side effects on open/close can bail out early.
 */
export function usePopoverState() {
  const [isOpen, setIsOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLElement>(null);

  const close = () => setIsOpen(false);
  const toggle = () => setIsOpen((open) => !open);

  useDismissOnOutsidePress(isOpen, close, [triggerRef, popoverRef]);
  const allowOpenChange = useTriggerToggle(isOpen, triggerRef);

  const setOpen = (next: boolean): boolean => {
    if (!allowOpenChange(next)) return false;
    setIsOpen(next);
    return true;
  };

  return { isOpen, triggerRef, popoverRef, toggle, close, setOpen };
}
