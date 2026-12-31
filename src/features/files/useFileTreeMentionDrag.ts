import { useLayoutEffect, useRef, type MouseEvent, type PointerEvent as ReactPointerEvent } from "react";
import { mentionToken } from "@/components/application/ai-chat/file-tags";
import { paneComposerHandle } from "@/features/chat/split/composer-bridge";
import { useSplitStore } from "@/features/chat/split/store";
import i18n from "@/lib/i18n";
import type { VisibleNode } from "./FileTreeRow";
import { createFileSplitDrop } from "./file-split-drop";
import { useFilesStore } from "./store";

const DRAG_THRESHOLD = 5;

function dropMention(target: HTMLElement, path: string) {
  const paneId = target.closest<HTMLElement>("[data-split-pane]")?.dataset.splitPane;
  const input = paneComposerHandle(paneId);
  if (!paneId || !input) return;
  // The global pendingMention signal belongs to the focused session. A drop
  // has its own explicit destination, even when another pane had focus.
  useSplitStore.getState().focusPane(paneId);
  input.focus();
  input.insertText(`${mentionToken(path)} `);
}

function createPreview(name: string) {
  const preview = document.createElement("span");
  preview.dataset.fileMentionPreview = "";
  preview.setAttribute("aria-hidden", "true");
  preview.className = "pointer-events-none fixed left-0 top-0 z-50 max-w-64 truncate rounded-md border border-separator-border bg-background-primary-default px-2 py-1 text-caption-1-medium text-text-primary shadow-dropdown";
  preview.textContent = name;
  document.body.append(preview);
  return preview;
}

// Percentages in a translation refer to the preview's own size. Clamp the
// label inside the viewport without measuring it on every pointer move.
function previewPosition({ clientX, clientY }: PointerEvent) {
  const x = `min(${clientX + 12}px, 100vw - 100% - 8px)`;
  const y = `min(${clientY + 12}px, 100vh - 100% - 8px)`;
  return `translate3d(${x}, ${y}, 0)`;
}

/** Tauri owns native file drops. Track internal rows with a captured pointer,
 * leaving touch scrolling and the row's sibling action buttons untouched. */
export function useFileTreeMentionDrag({ path, name, isDir }: VisibleNode) {
  const cancel = useRef<(() => void) | null>(null);
  const suppressClick = useRef(false);
  useLayoutEffect(() => () => cancel.current?.(), [path]);

  function onPointerDown(event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.button !== 0 || !event.isPrimary || cancel.current) return;
    suppressClick.current = false;
    if (event.pointerType === "touch") return;

    const button: HTMLButtonElement = event.currentTarget;
    const { pointerId, clientX, clientY } = event;
    button.setPointerCapture(pointerId);
    const controller = new AbortController();
    const { signal } = controller;
    let preview: HTMLElement | null = null;
    let target: HTMLElement | null = null;
    const split = isDir ? null : createFileSplitDrop();

    function targetAt({ clientX, clientY }: PointerEvent) {
      const hit = document.elementFromPoint(clientX, clientY);
      const mention = hit?.closest<HTMLElement>("[data-file-mention-target]") ?? null;
      const side = split?.update(mention ? null : hit, clientX);
      return { mention, side };
    }

    function finish() {
      controller.abort();
      cancel.current = null;
      if (button.hasPointerCapture(pointerId)) button.releasePointerCapture(pointerId);
      preview?.remove();
      split?.clear();
      target?.removeAttribute("data-file-mention-over");
    }

    function abortDrag() {
      suppressClick.current = true;
      finish();
    }
    cancel.current = abortDrag;

    button.addEventListener("pointermove", (e) => {
      if (e.pointerId !== pointerId) return;
      if (!preview) {
        if (Math.hypot(e.clientX - clientX, e.clientY - clientY) < DRAG_THRESHOLD) return;
        suppressClick.current = true;
        preview = createPreview(name);
      }
      const { mention: next } = targetAt(e);
      if (target !== next) {
        target?.removeAttribute("data-file-mention-over");
        target = next;
        target?.setAttribute("data-file-mention-over", "");
        preview.textContent = target ? i18n.t("files.dropToMention", { name }) : name;
      }
      preview.style.transform = previewPosition(e);
    }, { signal });

    button.addEventListener("pointerup", (e) => {
      if (e.pointerId !== pointerId) return;
      const drop = preview && targetAt(e);
      finish();
      if (drop?.mention) dropMention(drop.mention, path);
      else if (drop?.side) void useFilesStore.getState().openFile(path, undefined, drop.side);
    }, { signal });
    const onCancel = (e: PointerEvent) => {
      if (e.pointerId === pointerId) abortDrag();
    };
    button.addEventListener("pointercancel", onCancel, { signal });
    button.addEventListener("lostpointercapture", onCancel, { signal });
    window.addEventListener("blur", abortDrag, { signal });
    window.addEventListener("keydown", (e) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      abortDrag();
    }, { signal, capture: true });
  }

  // A captured pointer's synthetic click targets the original button even
  // when released outside. Keyboard activation has detail 0 and stays usable.
  function onClickCapture(event: MouseEvent) {
    if (suppressClick.current && event.detail > 0) {
      event.preventDefault();
      event.stopPropagation();
    }
  }

  return { onPointerDown, onClickCapture };
}
