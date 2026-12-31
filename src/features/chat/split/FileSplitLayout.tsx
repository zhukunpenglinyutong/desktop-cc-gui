import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import ArrowLeftRight from "lucide-react/dist/esm/icons/arrow-left-right";
import Maximize2 from "lucide-react/dist/esm/icons/maximize-2";
import MessageSquareText from "lucide-react/dist/esm/icons/message-square-text";
import { useFilesStore } from "@/features/files/store";
import { cx } from "@/utils/cx";
import { PANEL_TOGGLE_CLASSES } from "../panel-toggle-classes";
import { MIN_PANE_PX, SplitDivider } from "./SplitDivider";

const DEFAULT_RATIO = 0.47;

function ChatHeader({ title }: { title?: string }) {
  const { t } = useTranslation();
  const swap = useFilesStore((s) => s.swapFileSplit);
  return (
    <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border-button-default pr-2 pl-3 text-text-secondary">
      <MessageSquareText className="size-4 shrink-0" aria-hidden />
      <span className="min-w-0 flex-1 truncate text-body-medium text-text-primary" title={title}>
        {title || t("files.chatPane")}
      </span>
      <button
        type="button"
        title={t("files.swapSplit")}
        aria-label={t("files.swapSplit")}
        className={PANEL_TOGGLE_CLASSES}
        onClick={swap}
      >
        <ArrowLeftRight className="size-4" aria-hidden />
      </button>
      <button
        type="button"
        title={t("files.chatOnly")}
        aria-label={t("files.chatOnly")}
        className={PANEL_TOGGLE_CLASSES}
        onClick={() => useFilesStore.getState().clearActiveFile()}
      >
        <Maximize2 className="size-4" aria-hidden />
      </button>
    </div>
  );
}

/** Keep both surfaces at fixed React positions. Only their width, order and
 * visibility change. The chat side may itself contain several sessions. */
export function FileSplitLayout({ chat, editor, showChat, showEditor, title }: {
  chat: ReactNode;
  editor: ReactNode;
  showChat: boolean;
  showEditor: boolean;
  title?: string;
}) {
  const { t } = useTranslation();
  const area = useRef<HTMLDivElement>(null);
  const editorPane = useRef<HTMLDivElement>(null);
  const split = useFilesStore((s) => s.fileSplit);
  const focus = useFilesStore((s) => s.focusFileSplit);
  const both = showChat && showEditor;
  // Keyboard navigation leaves the old editor visible. Release its focus
  // before the composer's next-frame focus check, preserving a later click.
  useLayoutEffect(() => {
    const active = document.activeElement;
    if (both && split?.focus === "chat" && active instanceof HTMLElement && editorPane.current?.contains(active)) {
      active.blur();
    }
  }, [both, split?.focus]);
  const reversed = both && split?.side === "left";
  const [chatRatio, setChatRatio] = useState(DEFAULT_RATIO);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = area.current;
    if (!el || !both || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => setWidth(el.clientWidth));
    setWidth(el.clientWidth);
    observer.observe(el);
    return () => observer.disconnect();
  }, [both]);
  // Keep the user's preferred ratio when a sidebar temporarily narrows the center.
  const min = width ? Math.min(0.5, MIN_PANE_PX / width) : 0;
  const ratio = Math.max(min, Math.min(1 - min, chatRatio));
  const left = reversed ? 1 - ratio : ratio;
  const focusChat = () => focus("chat");
  const focusEditor = () => focus("editor");
  const pane = "flex min-w-0 flex-col overflow-hidden bg-background-primary-default";
  return (
    <div
      ref={area}
      data-file-split-area=""
      data-file-focus={both ? split?.focus : undefined}
      className={cx("group/file-area flex min-h-0 min-w-0 overflow-hidden",
        showChat || showEditor ? "relative flex-1" : "invisible absolute inset-0",
        reversed && "flex-row-reverse")}
    >
      <div
        className={cx(pane, showChat ? "relative flex-1" : "invisible absolute inset-0")}
        onPointerDownCapture={both ? focusChat : undefined}
        onFocusCapture={both ? focusChat : undefined}
      >
        {both && <ChatHeader title={title} />}
        {chat}
      </div>
      <div
        ref={editorPane}
        className={cx(pane, showEditor ? "relative shrink-0" : "invisible absolute inset-0")}
        style={showEditor ? { width: both ? `${(1 - ratio) * 100}%` : "100%" } : undefined}
        onPointerDownCapture={both ? focusEditor : undefined}
        onFocusCapture={both ? focusEditor : undefined}
      >
        {editor}
      </div>
      {both && (
        <SplitDivider
          divider={{
            branchId: "file", direction: "row", ratio: left,
            branchRect: { x: 0, y: 0, w: 1, h: 1 }, rect: { x: left, y: 0, w: 0, h: 1 },
          }}
          onResize={(value) => {
            if (min < 0.5) setChatRatio(reversed ? 1 - value : value);
          }}
          onReset={() => setChatRatio(DEFAULT_RATIO)}
        />
      )}
      {(["left", "right"] as const).map((side) => (
        <div key={side} aria-hidden className={cx(
          "pointer-events-none absolute inset-y-1 z-30 hidden w-[calc(50%-8px)] items-center justify-center rounded-lg bg-accent-500/15 ring-1 ring-border-focus-ring",
          side === "left" ? "left-1 group-data-[file-drop=left]/file-area:flex" : "right-1 group-data-[file-drop=right]/file-area:flex",
        )}>
          <span className="rounded-md bg-background-primary-default px-2 py-1 text-caption-1-medium text-text-primary shadow-dropdown">
            {t(side === "left" ? "files.openSplitLeft" : "files.openSplitRight")}
          </span>
        </div>
      ))}
    </div>
  );
}
