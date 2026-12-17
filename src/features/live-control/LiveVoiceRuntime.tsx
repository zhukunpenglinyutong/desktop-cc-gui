import { useEffect, useRef } from "react";
import { useLiveVoiceStore } from "./voice-store";

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    target.tagName === "INPUT" ||
    target.tagName === "TEXTAREA" ||
    target.tagName === "SELECT"
  );
}

/**
 * Main-window keyboard host for push-to-talk. Space is captured only outside
 * editable fields, so normal typing, chat drafts and code editors retain every
 * space keystroke.
 */
export function LiveVoiceRuntime() {
  const spaceTalking = useRef(false);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const comboPushToTalk =
        event.code === "Space" &&
        event.ctrlKey &&
        event.shiftKey &&
        !event.altKey &&
        !event.metaKey;
      const plainSpaceOutsideEditor =
        event.code === "Space" &&
        !event.ctrlKey &&
        !event.shiftKey &&
        !event.altKey &&
        !event.metaKey &&
        !isEditableTarget(event.target);
      if (
        (!comboPushToTalk && !plainSpaceOutsideEditor) ||
        event.repeat ||
        event.defaultPrevented
      ) {
        return;
      }
      const state = useLiveVoiceStore.getState();
      if (
        (state.phase !== "idle" && state.phase !== "ready") ||
        state.talking
      ) {
        return;
      }
      event.preventDefault();
      spaceTalking.current = true;
      void state.toggle();
    };

    const onKeyUp = (event: KeyboardEvent) => {
      if (event.code !== "Space" || !spaceTalking.current) return;
      event.preventDefault();
      spaceTalking.current = false;
      void useLiveVoiceStore.getState().releaseSpace();
    };

    const onBlur = () => {
      spaceTalking.current = false;
      void useLiveVoiceStore.getState().releaseSpace();
    };

    const onPageHide = () => {
      void useLiveVoiceStore.getState().stop();
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", onPageHide);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("pagehide", onPageHide);
    };
  }, []);

  return null;
}
