import { createPortal } from "react-dom";
import { useEffect, useLayoutEffect, useRef, useState } from "react";

type TooltipPlacement = "top" | "bottom";

interface VisibleTooltip {
  target: HTMLElement;
  text: string;
  x: number;
  y: number;
  placement: TooltipPlacement;
}

// Matches the base Tooltip default delay so both tooltip surfaces feel identical.
const SHOW_DELAY = 500;
const VIEWPORT_GUTTER = 16;
// Gap between the target and the tooltip box; the 8px SVG arrow bridges it.
const ARROW_OFFSET = 8;
// Subpixel border snapping moves the measured box by a fraction of a pixel
// after each write. Treat anything under 1px as already clamped.
const POSITION_EPSILON = 1;

function targetFromEvent(eventTarget: EventTarget | null, root: HTMLElement) {
  const element = eventTarget instanceof Element
    ? eventTarget
    : eventTarget instanceof Node
      ? eventTarget.parentElement
      : null;
  const target = element?.closest<HTMLElement>("[data-native-tooltip]");
  return target && root.contains(target) ? target : null;
}

// Pre-measurement estimate painted on the first (pre-clamp) render only; the
// layout effect below repositions the measured box before the browser paints.
function getPosition(target: HTMLElement) {
  const rect = target.getBoundingClientRect();
  const placement: TooltipPlacement = rect.top >= 80 ? "top" : "bottom";
  const x = Math.min(
    Math.max(rect.left + rect.width / 2, VIEWPORT_GUTTER),
    window.innerWidth - VIEWPORT_GUTTER,
  );
  return {
    x,
    y: placement === "top" ? rect.top - ARROW_OFFSET : rect.bottom + ARROW_OFFSET,
    placement,
  };
}

// Measured clamp. w-max on the node makes width max-content, so `left` cannot
// change the used width and writing the result back cannot reflow the box.
function clampMeasured(rect: DOMRect, width: number, height: number) {
  const halfWidth = width / 2;
  const x = Math.round(Math.min(
    Math.max(rect.left + rect.width / 2, VIEWPORT_GUTTER + halfWidth),
    window.innerWidth - VIEWPORT_GUTTER - halfWidth,
  ));

  const fitsAbove = rect.top - ARROW_OFFSET - height >= VIEWPORT_GUTTER;
  const fitsBelow =
    window.innerHeight - rect.bottom - ARROW_OFFSET - height >= VIEWPORT_GUTTER;
  const placement: TooltipPlacement = fitsAbove
    ? "top"
    : fitsBelow
      ? "bottom"
      : rect.top >= window.innerHeight - rect.bottom ? "top" : "bottom";

  const y = Math.round(placement === "top"
    ? Math.max(rect.top - ARROW_OFFSET, VIEWPORT_GUTTER + height)
    : Math.min(
        rect.bottom + ARROW_OFFSET,
        window.innerHeight - VIEWPORT_GUTTER - height,
      ));
  return { x, y, placement };
}

type SetVisible = React.Dispatch<React.SetStateAction<VisibleTooltip | null>>;

function syncTitle(element: HTMLElement) {
  const title = element.getAttribute("title");
  if (title) {
    element.dataset.nativeTooltip = title;
    // When the flag is already set the copy is ours, so a changed title
    // must refresh it; otherwise fill only an absent attribute.
    if (element.dataset.nativeTooltipAria !== undefined || !element.hasAttribute("aria-description")) {
      element.setAttribute("aria-description", title);
      element.dataset.nativeTooltipAria = "1";
    }
    // Keep an empty attribute so a later React removal still emits an
    // observable mutation after the native value has been intercepted.
    element.setAttribute("title", "");
    return;
  }
  // "" is our own placeholder — keep the copy. Only a fully removed
  // attribute means the owner retracted the title. (A moved DOM node,
  // e.g. a keyed list reorder, re-arrives via childList with the empty
  // placeholder still on it and must not lose its tooltip.)
  if (title !== null) return;
  delete element.dataset.nativeTooltip;
  if (element.dataset.nativeTooltipAria !== undefined) {
    element.removeAttribute("aria-description");
    delete element.dataset.nativeTooltipAria;
  }
}

function scan(node: Node) {
  if (node instanceof HTMLElement && node.hasAttribute("title")) syncTitle(node);
  if (!(node instanceof Element)) return;
  for (const element of node.querySelectorAll<HTMLElement>("[title]")) {
    syncTitle(element);
  }
}

function observeTitles(root: HTMLElement, onSync: (target: HTMLElement) => void, checkTarget: () => void) {
  scan(root);
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      if (record.type === "attributes" && record.target instanceof HTMLElement) {
        syncTitle(record.target);
        onSync(record.target);
        continue;
      }
      for (const node of record.addedNodes) scan(node);
    }
    checkTarget();
  });
  observer.observe(root, { subtree: true, childList: true, attributes: true, attributeFilter: ["title"] });
  return observer;
}

function listenForTooltips(
  root: HTMLElement,
  activeTarget: React.RefObject<HTMLElement | null>,
  scheduleShow: (target: HTMLElement) => void,
  hide: () => void,
  setVisible: SetVisible,
) {
  // Compare the closest tooltip target of both endpoints, not raw
  // containment: moving between nested titled elements (child with its own
  // title inside a titled parent) must swap the tooltip, and moving within
  // one target must not retrigger it.
  const onPointerOver = (event: PointerEvent) => {
    const target = targetFromEvent(event.target, root);
    if (!target) return;
    if (targetFromEvent(event.relatedTarget, root) === target) return;
    scheduleShow(target);
  };
  const onPointerOut = (event: PointerEvent) => {
    const target = targetFromEvent(event.target, root);
    if (!target) return;
    if (targetFromEvent(event.relatedTarget, root) === target) return;
    if (activeTarget.current === target) hide();
  };
  const onFocusIn = (event: FocusEvent) => {
    const target = targetFromEvent(event.target, root);
    if (target) scheduleShow(target);
  };
  const onFocusOut = (event: FocusEvent) => {
    const target = targetFromEvent(event.target, root);
    if (!target) return;
    const related = event.relatedTarget;
    if (related instanceof Node && target.contains(related)) return;
    if (activeTarget.current === target) hide();
  };
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape") hide();
  };
  // Pressing a control usually navigates or opens a surface; a lingering
  // tooltip on top of it reads as a stuck overlay.
  const onPointerDown = () => hide();
  const onScroll = () => hide();
  const onResize = () => {
    setVisible((current) => {
      if (!current || !current.target.isConnected) return null;
      return { ...current, ...getPosition(current.target) };
    });
  };

  root.addEventListener("pointerover", onPointerOver);
  root.addEventListener("pointerout", onPointerOut);
  root.addEventListener("pointerdown", onPointerDown, true);
  root.addEventListener("focusin", onFocusIn);
  root.addEventListener("focusout", onFocusOut);
  document.addEventListener("keydown", onKeyDown, true);
  window.addEventListener("scroll", onScroll, true);
  window.addEventListener("resize", onResize);
  return () => {
    root.removeEventListener("pointerover", onPointerOver);
    root.removeEventListener("pointerout", onPointerOut);
    root.removeEventListener("pointerdown", onPointerDown, true);
    root.removeEventListener("focusin", onFocusIn);
    root.removeEventListener("focusout", onFocusOut);
    document.removeEventListener("keydown", onKeyDown, true);
    window.removeEventListener("scroll", onScroll, true);
    window.removeEventListener("resize", onResize);
  };
}

function useTitleWatcher(setVisible: SetVisible) {
  const activeTarget = useRef<HTMLElement | null>(null);
  const showTimer = useRef<number | null>(null);
  useEffect(() => {
    // document.body, not #root: portaled overlays (context menu, dialogs)
    // live outside the React root and must be intercepted too.
    const root = document.body;

    const clearShowTimer = () => {
      if (showTimer.current !== null) {
        window.clearTimeout(showTimer.current);
        showTimer.current = null;
      }
    };

    const hide = () => {
      clearShowTimer();
      activeTarget.current = null;
      setVisible(null);
    };

    const scheduleShow = (target: HTMLElement) => {
      const text = target.dataset.nativeTooltip;
      if (!text) return;
      clearShowTimer();
      activeTarget.current = target;
      showTimer.current = window.setTimeout(() => {
        showTimer.current = null;
        const text = target.dataset.nativeTooltip;
        if (!target.isConnected || !text) return;
        const position = getPosition(target);
        setVisible({ target, text, ...position });
      }, SHOW_DELAY);
    };

    const refreshTitle = (target: HTMLElement) => {
      if (activeTarget.current !== target) return;
      const text = target.dataset.nativeTooltip;
      if (text) setVisible((current) => current ? { ...current, text } : current);
      else hide();
    };
    const observer = observeTitles(root, refreshTitle, () => {
      // A deleted or refreshed row can leave its tooltip in a stale position.
      const active = activeTarget.current;
      if (active && !active.isConnected) hide();
    });
    const unsubscribe = listenForTooltips(root, activeTarget, scheduleShow, hide, setVisible);
    return () => {
      hide();
      observer.disconnect();
      unsubscribe();
    };
  }, [setVisible]);
}

function useMeasuredTooltip() {
  const [visible, setVisible] = useState<VisibleTooltip | null>(null);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  // Position we already published. The effect depends on `visible`, so writing
  // x/y back would measure again; long titles reflow and that never settles.
  const clamped = useRef<{ text: string; x: number; y: number; placement: TooltipPlacement } | null>(null);

  useTitleWatcher(setVisible);

  // The estimate clamps only the anchor point, so wide or tall tips could hang
  // off an edge. Measure once per text/position and publish a single correction.
  // Feeding every measured pixel back into `visible` re-runs this effect; long
  // titles then reflow and React hits the nested update limit.
  useLayoutEffect(() => {
    const element = tooltipRef.current;
    if (!visible || !element) {
      clamped.current = null;
      return;
    }
    const published = clamped.current;
    if (
      published &&
      published.text === visible.text &&
      published.placement === visible.placement &&
      published.x === visible.x &&
      published.y === visible.y
    ) {
      return;
    }
    const { width, height } = element.getBoundingClientRect();
    if (!width || !height) return;
    const next = clampMeasured(visible.target.getBoundingClientRect(), width, height);
    if (
      visible.placement === next.placement &&
      Math.abs(visible.x - next.x) < POSITION_EPSILON &&
      Math.abs(visible.y - next.y) < POSITION_EPSILON
    ) {
      clamped.current = { text: visible.text, x: visible.x, y: visible.y, placement: visible.placement };
      return;
    }
    clamped.current = { text: visible.text, ...next };
    setVisible((current) =>
      current && current.text === visible.text ? { ...current, ...next } : current,
    );
  }, [visible]);

  return { tooltipRef, visible };
}

/**
 * Converts native HTML title attributes into the app TooltipContent surface.
 * This keeps legacy and third-party UI on the same themed tooltip treatment
 * without requiring every title-bearing control to be manually rewritten.
 *
 * The intercepted text is also copied to `aria-description` so clearing the
 * title attribute does not strip the accessible description from controls
 * that relied on it. The watcher sits on document.body so overlays portalled
 * outside the React root (context menu, dialogs) get the same treatment.
 */
export function NativeTitleTooltip() {
  const { tooltipRef, visible } = useMeasuredTooltip();
  if (!visible) return null;
  const transform = visible.placement === "top"
    ? "translate(-50%, -100%)"
    : "translateX(-50%)";
  return createPortal(
    <div
      ref={tooltipRef}
      role="tooltip"
      // react-aria-components 的弹层自带 z-index: 100000（实测；出处是 react-aria 的
      // private/overlays/useOverlayPosition.js 里写死的 `zIndex: 100000`，不是 CSS
      // 变量，所以这里只能取一个比它大的常数），而气泡原先用 z-[130]：只要气泡与弹层
      // 重叠就被弹层盖住——弹层里的行（例如状态栏分支列表）悬停时提示完全看不见，
      // 弹层外的元素却正常。气泡是 pointer-events-none 的临时浮层，必须压在所有弹层之上。
      className="pointer-events-none fixed z-[100001] w-max max-w-[min(360px,calc(100vw-32px))] rounded-lg border border-border-button-default bg-background-primary-default px-2 py-1 text-caption-1-medium text-text-secondary shadow-dropdown whitespace-pre-line break-words transition duration-150 ease-out starting:opacity-0 starting:scale-95 data-[placement=bottom]:origin-top data-[placement=top]:origin-bottom"
      data-placement={visible.placement}
      style={{ left: visible.x, top: visible.y, transform }}
    >
      {visible.text}
      <svg
        aria-hidden
        viewBox="0 0 8 8"
        className={visible.placement === "top"
          ? "absolute -bottom-2 left-1/2 size-2 -translate-x-1/2 fill-background-primary-default stroke-border-button-default"
          : "absolute -top-2 left-1/2 size-2 -translate-x-1/2 rotate-180 fill-background-primary-default stroke-border-button-default"}
      >
        <path d="M0 0 L4 4 L8 0" />
      </svg>
    </div>,
    document.body,
  );
}
