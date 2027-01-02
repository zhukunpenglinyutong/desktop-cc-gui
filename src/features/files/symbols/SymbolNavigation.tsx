import { useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import type { EditorView } from "@codemirror/view";
import { useTranslation } from "react-i18next";
import X from "lucide-react/dist/esm/icons/x";
import { FIND_ICON_BUTTON_CLASS, FIND_PANEL_ANIMATION_CLASS } from "@/components/base/find-panel/find-panel-ui";
import { useChatStore } from "@/features/chat/store";
import { IS_MAC } from "@/lib/platform";
import { cx } from "@/utils/cx";
import { useFilesStore } from "../store";
import type { Location } from "./locations";
import { lookupSymbol, registerSourceEditor, symbolTarget, symbolWorkspace, type SymbolResult } from "./lookup";
import { symbolAt } from "./syntax";

interface Popup {
  name: string;
  style: CSSProperties;
  result?: SymbolResult;
  failed?: boolean;
  close: () => void;
  jump: (item: Location) => void;
}

function placement(view: EditorView, anchor: { top: number; bottom: number; left: number }): CSSProperties {
  const rect = view.dom.getBoundingClientRect();
  const above = anchor.top - rect.top;
  const below = rect.bottom - anchor.bottom;
  const width = Math.max(0, Math.min(410, rect.width - 16));
  return {
    width, left: Math.max(8, Math.min(anchor.left - rect.left, rect.width - width - 8)),
    maxHeight: Math.max(90, Math.min(340, Math.max(above, below) - 14)),
    ...(below >= above ? { top: rect.height - below + 5 } : { bottom: rect.height - above + 5 }),
  };
}

function jumpTo(path: string, root: string | undefined, item: Location) {
  const { activeFilePath, openFile } = useFilesStore.getState();
  if (activeFilePath !== path) return;
  const { name, column, line, rel } = item;
  void openFile(symbolTarget(path, root, rel), {
    from: line, to: line, symbol: { name, column },
  });
}

export function SymbolNavigation({ view, path, active, draft }: {
  view: EditorView; path: string; active: boolean; draft: string;
}) {
  const { t } = useTranslation();
  const panel = useRef<HTMLDivElement>(null);
  const [popup, setPopup] = useState<Popup | null>(null);
  const treeRoot = useFilesStore(s => s.root);
  const workspace = useChatStore(s => s.active?.workspacePath);
  const workspaces = useChatStore(s => s.workspaces);
  const root = useMemo(() => symbolWorkspace(path, [
    workspace ?? "", treeRoot, ...workspaces.filter(w => !w.meta?.wsl).map(w => w.path),
  ]), [path, treeRoot, workspace, workspaces]);

  useLayoutEffect(() => registerSourceEditor(path, view), [path, view]);
  useLayoutEffect(() => {
    if (!active) return;
    let request: AbortController | undefined;
    let timer: ReturnType<typeof setTimeout>;
    const dismiss = () => {
      if (!request) return;
      clearTimeout(timer);
      request.abort();
      request = undefined;
      setPopup(null);
    };
    const close = () => {
      dismiss();
      view.focus();
    };

    function show(pos: number, rect: { top: number; left: number; bottom: number }, direct: boolean) {
      dismiss();
      const symbol = symbolAt(view.state, pos);
      if (!symbol) return;
      const { name, position } = symbol;
      const { doc } = view.state;
      request = new AbortController();
      const { signal } = request;
      const current = () => !signal.aborted && doc === view.state.doc && view.dom.isConnected;
      const jump = (item: Location) => {
        if (!current()) return;
        dismiss();
        jumpTo(path, root, item);
      };
      const next = { name, style: placement(view, rect), close, jump };
      // Give double-click selection a chance to cancel before any disk work.
      timer = setTimeout(async () => {
        if (!current() || (!direct && !view.state.selection.main.empty)) return;
        setPopup(next);
        try {
          const result = await lookupSymbol(view, path, root, name, position, signal);
          if (!current()) return;
          const defs = result.items.filter(item => item.kind === "definition");
          if (direct && !result.candidates && defs.length === 1) jump(defs[0]);
          else setPopup({ ...next, result });
        } catch {
          if (current()) setPopup({ ...next, failed: true });
        }
      }, direct ? 0 : 180);
    }
    const linkAt = (event: MouseEvent) =>
      event.target instanceof Element ? event.target.closest<HTMLElement>(".cm-symbol-link") : null;
    const modified = (event: MouseEvent) => IS_MAC ? event.metaKey : event.ctrlKey;
    const mouseDown = (event: MouseEvent) => {
      if (event.button === 0 && modified(event) && !event.shiftKey && !event.altKey && linkAt(event)) {
        // A modified click on a link must not also add a CodeMirror cursor.
        event.preventDefault();
        event.stopPropagation();
      }
    };
    const click = (event: MouseEvent) => {
      if (event.button !== 0 || event.detail > 1 || event.shiftKey || event.altKey || (IS_MAC && event.ctrlKey)) return;
      const link = linkAt(event);
      if (!link || (!modified(event) && !view.state.selection.main.empty)) return;
      show(view.posAtDOM(link), link.getBoundingClientRect(), modified(event));
    };
    const outside = (event: Event) => {
      if (event.type === "focusin" && view.dom.contains(event.target as Node)) return;
      if (request && !panel.current?.contains(event.target as Node)) dismiss();
    };
    const keydown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if (event.key === "F12" && view.hasFocus && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) {
        const pos = view.state.selection.main.head;
        const rect = view.coordsAtPos(pos);
        if (!rect || !symbolAt(view.state, pos)) return;
        event.preventDefault();
        show(pos, rect, true);
      } else if (request && event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        close();
      } else if (panel.current && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
        const rows = Array.from(panel.current.querySelectorAll<HTMLButtonElement>("[data-symbol-location]"));
        if (!rows.length) return;
        event.preventDefault();
        event.stopPropagation();
        const index = rows.indexOf(document.activeElement as HTMLButtonElement);
        const next = event.key === "ArrowDown" ? index + 1 : index <= 0 ? rows.length - 1 : index - 1;
        rows[next % rows.length].focus();
      } else if (request && view.hasFocus && event.key !== "Tab") dismiss();
    };
    view.contentDOM.addEventListener("mousedown", mouseDown, true);
    view.contentDOM.addEventListener("click", click);
    view.scrollDOM.addEventListener("scroll", dismiss);
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside, true);
    document.addEventListener("keydown", keydown, true);
    window.addEventListener("resize", dismiss);
    return () => {
      dismiss();
      view.contentDOM.removeEventListener("mousedown", mouseDown, true);
      view.contentDOM.removeEventListener("click", click);
      view.scrollDOM.removeEventListener("scroll", dismiss);
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside, true);
      document.removeEventListener("keydown", keydown, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [active, draft, path, root, view]);

  if (!active || !popup) return null;
  const { result, name, close, jump } = popup;
  const title = t("files.symbols.title", { name });
  return (
    <div ref={panel} role="region" aria-label={title} style={popup.style}
      className={cx("absolute z-30 flex flex-col overflow-hidden rounded-lg border border-border-button-default bg-background-primary-default text-text-primary shadow-lg", FIND_PANEL_ANIMATION_CLASS)}>
      <div className="flex shrink-0 items-center gap-2 border-b border-border-button-default py-1.5 pr-1.5 pl-3">
        <code className="min-w-0 flex-1 truncate text-body-2-medium" title={name}>{name}</code>
        <span className="text-caption-1-regular text-text-tertiary">
          {result?.candidates ? t("files.symbols.candidates") : t("files.symbols.locations")}
        </span>
        <button className={FIND_ICON_BUTTON_CLASS} type="button" aria-label={t("files.symbols.close")}
          title={t("files.symbols.close")} onClick={close}><X className="size-3.5" aria-hidden /></button>
      </div>
      <div className="min-h-0 overflow-auto overscroll-contain p-1">
        {!result?.items.length && (
          <p role="status" className="px-2 py-2 text-caption-1-regular text-text-tertiary">
            {t(popup.failed ? "files.symbols.error" : result ? "files.symbols.empty" : "files.symbols.loading")}
          </p>
        )}
        {result?.items.map(item => (
          <button type="button" key={[item.rel, item.line, item.column].join(":")}
            className="flex w-full cursor-pointer flex-col gap-0.5 rounded-md px-2 py-1.5 text-left outline-none transition-colors duration-150 hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none"
            data-symbol-location={item.kind} onClick={() => jump(item)}>
            <span className="flex w-full items-center gap-2 text-caption-1-medium">
              <span className={cx("shrink-0 rounded-sm px-1.5 py-0.5",
                item.kind === "definition" ? "bg-button-ghost-background text-button-ghost-foreground" : "bg-badge-neutral-background text-text-secondary")}>
                {t("files.symbols." + item.kind)}
              </span>
              <span className="min-w-0 truncate" dir="rtl" title={item.rel}><bdi>{item.rel}</bdi></span>
              <span className="shrink-0 text-text-tertiary">L{item.line}</span>
            </span>
            <code className="w-full truncate text-caption-1-regular text-text-secondary">
              {item.before}<strong className="text-button-ghost-foreground">{item.name}</strong>{item.after}
            </code>
          </button>
        ))}
      </div>
      {result && (result.partial || result.scope !== "workspace") && (
        <p role="status" className="shrink-0 px-3 py-1.5 text-caption-1-regular text-text-tertiary">
          {t(result.scope === "failed" ? "files.symbols.workspaceError"
            : result.partial ? "files.symbols.partial" : "files.symbols.current")}
        </p>
      )}
    </div>
  );
}
