import Globe from "lucide-react/dist/esm/icons/globe";
import MessageSquarePlus from "lucide-react/dist/esm/icons/message-square-plus";
import Plus from "lucide-react/dist/esm/icons/plus";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ReactNode } from "react";
import { needsWindowControls, useTitlebarStyle } from "@/features/settings/titlebar";
import type { SessionMeta } from "@/lib/ipc";
import { IS_MAC } from "@/lib/platform";
import { WindowControls } from "@/components/application/window-controls";
import { ContextMenu } from "@/components/context-menu";
import { cx } from "@/utils/cx";
import { useOptionalSplitDrag } from "../split/drag";
import { SessionTab, type SessionTabItem } from "./SessionTab";
import { useTabDragReorder } from "./use-tab-drag-reorder";
import { useTabStripChrome } from "./use-tab-strip-chrome";
import { TabStripContextMenu } from "./TabStripContextMenu";

export type { SessionTabItem };

/** Trailing "+" tab button: click = new session, right-click = the
 *  session/browser chooser anchor. */
function NewTabButton({
  onNew,
  onNewBrowser,
  onOpenMenu,
}: {
  onNew: () => void;
  onNewBrowser?: () => void;
  onOpenMenu: (point: { x: number; y: number }) => void;
}) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      aria-label={t("chat.newChat")}
      title={t("chat.newChat")}
      onClick={onNew}
      onContextMenu={
        onNewBrowser
          ? (e) => {
              e.preventDefault();
              onOpenMenu({ x: e.clientX, y: e.clientY });
            }
          : undefined
      }
      className="ml-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-foreground-icon-tertiary opacity-0 transition-opacity hover:bg-background-secondary-hover hover:text-foreground-icon-primary focus-visible:opacity-100 group-hover:opacity-100"
    >
      <Plus className="size-4" aria-hidden />
    </button>
  );
}

/** New-session / new-browser menu, anchored where the right-click landed. */
function NewTabMenu({
  menu,
  onNew,
  onNewBrowser,
  onDismiss,
}: {
  menu: { x: number; y: number };
  onNew: () => void;
  onNewBrowser: () => void;
  onDismiss: () => void;
}) {
  const { t } = useTranslation();
  return (
    <ContextMenu
      x={menu.x}
      y={menu.y}
      ariaLabel={t("chat.newChat")}
      entries={[
        {
          id: "new-session",
          label: t("chat.newSession"),
          icon: <MessageSquarePlus className="size-4" aria-hidden />,
          onSelect: onNew,
        },
        {
          id: "new-browser",
          label: t("chat.newBrowser"),
          icon: <Globe className="size-4" aria-hidden />,
          onSelect: onNewBrowser,
        },
      ]}
      onClose={onDismiss}
    />
  );
}

interface SessionTabStripProps {
  tabs: SessionTabItem[];
  activeKey: string | null;
  onSelect: (key: string) => void;
  onClose: (key: string) => void;
  /** Tab right-click menu entry: close every tab. Omit to hide the menu. */
  onCloseAll?: () => void;
  /** Tab right-click menu entry: close every tab but the target. */
  onCloseInactive?: (targetKey?: string) => void;
  /** Tab right-click menu entry: close all tabs to the left of the target tab. */
  onCloseLeft?: (targetKey: string) => void;
  /** Tab right-click menu entry: close all tabs to the right of the target tab. */
  onCloseRight?: (targetKey: string) => void;
  /** Tab right-click menu entry: export a session tab to Markdown. */
  onExportSession?: (session: SessionMeta) => void;
  closeLabel: string;
  /** Drag-reorder: dragged tab key dropped before/after a target tab key. */
  onReorder?: (draggedKey: string, targetKey: string, before: boolean) => void;
  /** Invoked by the trailing "+" button; omit to hide it. */
  onNew?: () => void;
  /** "+" button right-click menu entry: open a browser tab. When set, the
   *  button's context menu offers 新建会话 and 新建浏览器; left-click stays
   *  onNew. Right-clicking the strip's blank area opens the same menu. */
  onNewBrowser?: () => void;
  /** Buttons pinned to the strip's right edge, outside the scrolling tabs. */
  actions?: ReactNode;
  /** Node pinned left of the tabs (e.g. a sidebar expand button). */
  leading?: ReactNode;
  /** Reserve the macOS traffic-light inset; turn off while the full-height
   *  sidebar owns the titlebar's left edge. Default true. */
  trafficLightInset?: boolean;
}

function useStripControls({ tabs, activeKey, onReorder }: SessionTabStripProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  // 页签向下拖出页签条 = 拖到对话区分屏（横向仍是排序）。没有分屏 provider 时
  // （独立渲染/测试）保持原行为。
  const splitDrag = useOptionalSplitDrag();
  const handleDragOut = useCallback(
    (tab: SessionTabItem, event: PointerEvent) => {
      if (!splitDrag || !tab.session) return false;
      // 交接发生在 pointermove 上：那里 `button` 是 -1（“没有按键变化”），
      // 按拖拽起点重建一个显式的左键事件，拖拽层才认。
      splitDrag.startDrag(
        { kind: "session", session: tab.session, label: tab.label },
        {
          button: 0,
          clientX: event.clientX,
          clientY: event.clientY,
          pointerType: event.pointerType,
        },
      );
      return true;
    },
    [splitDrag],
  );
  const { dropTarget, suppressClickRef, handleTabPointerDown } = useTabDragReorder(
    onReorder,
    splitDrag ? handleDragOut : undefined,
  );
  const titlebarStyle = useTitlebarStyle();
  // 左侧红绿灯区：macOS 系统原生红绿灯 或 Windows 仿 mac 自绘按钮。
  const customControls = needsWindowControls(titlebarStyle);
  const [menu, setMenu] = useState<{ x: number; y: number; tab: SessionTabItem } | null>(null);
  const handleShowTabMenu = useCallback((tab: SessionTabItem, position: { x: number; y: number }) => {
    setMenu({ ...position, tab });
  }, []);
  // The menu holds a snapshot of the right-clicked tab. If that tab leaves
  // the strip while the menu is open (⌘W, an external close, a new chat
  // re-keyed to its native id), drop the menu instead of letting Close
  // Others / Split act on a tab that no longer exists.
  const menuTargetOpen = menu !== null && tabs.some((tab) => tab.key === menu.tab.key);
  useEffect(() => {
    if (menu && !menuTargetOpen) setMenu(null);
  }, [menu, menuTargetOpen]);
  // "+" button right-click menu (新建会话 / 新建浏览器), separate anchor
  // state from the tab menu.
  const [newMenu, setNewMenu] = useState<{ x: number; y: number } | null>(null);
  const { handleTabListKeyDown } = useTabStripChrome({
    scrollRef,
    activeKey,
    tabCount: tabs.length,
  });
  function showNewMenu(e: React.MouseEvent<HTMLDivElement>) {
    // 标签或“+”各自处理右键，只在直接命中空白区域时打开新建菜单。
    if (e.defaultPrevented || e.target !== e.currentTarget) return;
    e.preventDefault();
    setNewMenu({ x: e.clientX, y: e.clientY });
  }

  return {
    scrollRef, dropTarget, suppressClickRef, handleTabPointerDown, customControls, handleShowTabMenu,
    menu, menuTargetOpen, setMenu, newMenu, setNewMenu, showNewMenu, handleTabListKeyDown,
  };
}

/**
 * Conversation tab strip doubling as the window drag region (overlay
 * titlebar). data-tauri-drag-region="deep" lets Tauri drag the window —
 * and toggle maximize on double-click — from any non-interactive spot in
 * the strip (its own padding, the scroll container's blank tail); tabs and
 * buttons stay clickable. Tabs scroll horizontally without a scrollbar and
 * vertical wheel deltas translate to horizontal scroll, like VSCode.
 */
export function SessionTabStrip(props: SessionTabStripProps) {
  const {
    tabs,
    activeKey,
    onSelect,
    onClose,
    onCloseAll,
    onCloseInactive,
    onCloseLeft,
    onCloseRight,
    onExportSession,
    closeLabel,
    onReorder,
    actions,
    onNew,
    onNewBrowser,
    leading,
    trafficLightInset = true,
  } = props;
  const {
    scrollRef, dropTarget, suppressClickRef, handleTabPointerDown, customControls, handleShowTabMenu,
    menu, menuTargetOpen, setMenu, newMenu, setNewMenu, showNewMenu, handleTabListKeyDown,
  } = useStripControls(props);
  return (
    <div
      data-tauri-drag-region="deep"
      data-tab-strip=""
      className={cx(
        "flex h-10 shrink-0 items-center border-b border-separator-border bg-background-primary-default select-none",
        (IS_MAC || customControls) && trafficLightInset && "pl-[80px]",
      )}
    >
      {customControls && trafficLightInset && (
        <div className="flex h-full shrink-0 items-center pl-3 pr-4">
          <WindowControls />
        </div>
      )}
      {leading && <div className="flex h-full shrink-0 items-center pl-2">{leading}</div>}
      <div
        ref={scrollRef}
        onKeyDown={handleTabListKeyDown}
        onContextMenu={onNew && onNewBrowser ? showNewMenu : undefined}
        className="group scrollbar-none flex min-w-0 flex-1 items-center overflow-x-auto px-2"
      >
        <div role="tablist" aria-label="tabs" className="flex min-w-0 items-center gap-1">
          {tabs.map((tab) => (
            <SessionTab
              key={tab.key}
              tab={tab}
              isActive={tab.key === activeKey}
              dragged={dropTarget?.draggedKey === tab.key}
              dropBefore={dropTarget?.key === tab.key ? dropTarget.before : null}
              closeLabel={closeLabel}
              onShowMenu={handleShowTabMenu}
              onSelect={onSelect}
              onClose={onClose}
              onPointerDown={onReorder ? handleTabPointerDown(tab) : undefined}
              suppressClickRef={suppressClickRef}
            />
          ))}
        </div>
        {onNew && (
          <NewTabButton
            onNew={onNew}
            onNewBrowser={onNewBrowser}
            onOpenMenu={setNewMenu}
          />
        )}
      </div>
      {actions && (
        <div className="flex h-full shrink-0 items-center">
          {actions}
        </div>
      )}
      <TabStripContextMenu
        menu={menuTargetOpen ? menu : null}
        tabs={tabs}
        onCloseAll={onCloseAll}
        onCloseInactive={onCloseInactive}
        onCloseLeft={onCloseLeft}
        onCloseRight={onCloseRight}
        onExportSession={onExportSession}
        onDismiss={() => setMenu(null)}
      />
      {newMenu && onNewBrowser && onNew && (
        <NewTabMenu
          menu={newMenu}
          onNew={onNew}
          onNewBrowser={onNewBrowser}
          onDismiss={() => setNewMenu(null)}
        />
      )}
    </div>
  );
}
