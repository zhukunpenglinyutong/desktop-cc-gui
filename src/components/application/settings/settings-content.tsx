"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";
import X from "lucide-react/dist/esm/icons/x";
import { SettingsAnchorFlashProvider } from "./settings-rows";
import { cx } from "@/utils/cx";

/** Reading column shared by the content title row and every page body:
 *  centered in the pane so wide windows keep rows compact (label left,
 *  control right) instead of stretching them edge to edge. */
const CONTENT_COLUMN = "mx-auto w-full max-w-[720px]";

/** Wider reading column for pages whose body is a row of equal cards with a
 *  label + control header each (远程访问 › 外网访问). At 720 the three cards get
 *  234px and the widest header ("部署中转" / "Deploy relay" + its two buttons)
 *  needs ~248 / ~284, so the label wrapped onto a second line. */
const WIDE_CONTENT_COLUMN = "mx-auto w-full max-w-[880px]";

/** Pages that read wider than the default column. */
const WIDE_PAGES: Record<string, true> = { webAccess: true };

/** Search-hit reveal: how long the target row keeps its ring once it is on
 *  screen, and how long the shell waits for a page to paint it — 通用 only
 *  renders its rows after its settings read lands, so a click usually reveals
 *  a row that does not exist yet. */
const ANCHOR_FLASH_MS = 1200;
const ANCHOR_WAIT_MS = 3000;

/** Reveal scroll: jump in place when the user asked for reduced motion. */
function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export interface AnchorRequest {
  anchor: string;
  activatorAnchor?: string;
}

/** An activator or its row can mount late, e.g. after reading app settings. */
function waitForSettingAnchor(
  container: HTMLDivElement,
  request: AnchorRequest,
  onReveal: (target: HTMLElement) => void,
) {
  let activated = false;
  const find = (target: string) =>
    container.querySelector<HTMLElement>(
      `[data-setting-anchor="${target}"]`,
    );
  const reveal = () => {
    // Open the declared activator once — a pane tab or a collapsed card the
    // row lives behind. It may be the target itself (a settings-page tab the
    // hit names): selecting it is what makes that landing meaningful. A tab
    // that already reports itself selected is never clicked again (that
    // would close it).
    const opener = request.activatorAnchor
      ? find(request.activatorAnchor)
      : null;
    const alreadyOpen = (el: HTMLElement) =>
      el.getAttribute("aria-pressed") === "true" ||
      el.getAttribute("aria-expanded") === "true";
    if (opener && !activated && !alreadyOpen(opener)) {
      activated = true;
      opener.click();
    }
    const target = find(request.anchor);
    if (!target) return false;
    onReveal(target);
    return true;
  };
  if (reveal()) return;
  const observer = new MutationObserver(() => {
    if (reveal()) stop();
  });
  const timeout = window.setTimeout(stop, ANCHOR_WAIT_MS);
  function stop() {
    observer.disconnect();
    window.clearTimeout(timeout);
  }
  observer.observe(container, { childList: true, subtree: true });
  return stop;
}

function useAnchorReveal(anchorRequest: AnchorRequest | null) {
  const bodyRef = useRef<HTMLDivElement | null>(null);
  /** Whether the request's anchor is currently flashing. A transient
   *  timer-driven flag, not a copy of the anchor prop: the anchor itself is
   *  read from `anchorRequest` when rendering the provider, so no prop value
   *  is stored and nothing survives a request change. */
  const [flashOn, setFlashOn] = useState(false);

  useEffect(() => {
    const request = anchorRequest;
    if (!request) return;
    const container = bodyRef.current;
    if (!container) return;
    setFlashOn(false);
    let flashTimer: number | undefined;
    const stopWaiting = waitForSettingAnchor(container, request, (target) => {
      target.scrollIntoView?.({
        block: "center",
        behavior: prefersReducedMotion() ? "auto" : "smooth",
      });
      setFlashOn(true);
      flashTimer = window.setTimeout(
        () => setFlashOn(false),
        ANCHOR_FLASH_MS,
      );
    });
    return () => {
      stopWaiting?.();
      window.clearTimeout(flashTimer);
    };
  }, [anchorRequest]);
  return { bodyRef, flashOn };
}

/** The content pane: fixed title row (doubling as a window drag region) and
 *  the scrollable page body on the shared reading column. */
export function SettingsContent({
  ariaLabel,
  page,
  titles,
  renderHeaderActions,
  renderPage,
  anchorRequest,
  contentScrolled,
  onContentScrolled,
  onClose,
}: {
  ariaLabel: string;
  page: string;
  titles: Record<string, string>;
  renderHeaderActions?: (key: string) => ReactNode;
  renderPage: (key: string) => ReactNode;
  /** Search hit to reveal: object identity is the request token, so choosing
   *  the same hit twice scrolls (and flashes) again. */
  anchorRequest: AnchorRequest | null;
  contentScrolled: boolean;
  onContentScrolled: (scrolled: boolean) => void;
  onClose: () => void;
}) {
  const { bodyRef, flashOn } = useAnchorReveal(anchorRequest);
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* The title row doubles as a window drag region ("deep": blank spots
          drag, Tauri toggles maximize on double-click, buttons stay
          clickable). Title and page body share the page's column (same px,
          same padding), so wide windows center both on one axis; the close
          button sits in the title's grid cell (justify-self) and never
          shifts that axis. */}
      <div
        data-tauri-drag-region="deep"
        className="grid shrink-0 items-center px-4 pt-4 pb-3 md:px-8 md:pt-16 select-none"
      >
        <div
          className={cx(
            WIDE_PAGES[page] ? WIDE_CONTENT_COLUMN : CONTENT_COLUMN,
            "col-start-1 row-start-1 flex min-w-0 items-center gap-3 pr-8",
          )}
        >
          <h2 className="shrink-0 text-title-2-medium text-text-primary">
            {titles[page] ?? page}
          </h2>
          {renderHeaderActions?.(page)}
        </div>
        <button
          type="button"
          aria-label={ariaLabel}
          onClick={onClose}
          className={cx(
            "col-start-1 row-start-1 justify-self-end flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-full",
            "bg-background-tertiary-default text-foreground-icon-secondary",
            "transition-colors duration-150 ease hover:bg-background-tertiary-hover",
            "outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring",
          )}
        >
          <X className="size-4" aria-hidden />
        </button>
      </div>
      <div className="relative min-h-0 flex-1">
        <div
          className="h-full overflow-y-auto px-4 pb-4 md:px-8 md:pb-8"
          onScroll={(e) => onContentScrolled(e.currentTarget.scrollTop > 0)}
        >
          <div
            className={WIDE_PAGES[page] ? WIDE_CONTENT_COLUMN : CONTENT_COLUMN}
            ref={bodyRef}
          >
            <SettingsAnchorFlashProvider anchor={flashOn ? anchorRequest?.anchor ?? null : null}>
              {renderPage(page)}
            </SettingsAnchorFlashProvider>
          </div>
        </div>
        {/* Progressive top fade — eases in once the page is scrolled so
            content dissolves under the title row instead of hard-cutting. */}
        <div
          aria-hidden
          className={cx(
            "pointer-events-none absolute inset-x-0 top-0 h-10 bg-linear-to-b from-background-primary-default to-transparent",
            "transition-opacity duration-200 ease-out",
            contentScrolled ? "opacity-100" : "opacity-0",
          )}
        />
      </div>
    </div>
  );
}
