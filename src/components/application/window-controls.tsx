import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isWeb } from "@/lib/platform";

import { cx } from "@/utils/cx";

function useWindowCaptions() {
  const { t } = useTranslation();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (isWeb) return;
    let win: ReturnType<typeof getCurrentWindow>;
    try {
      win = getCurrentWindow();
    } catch (error) {
      console.error("Failed to access the current window", error);
      return;
    }
    let alive = true;
    let revision = 0;
    const refresh = () => {
      if (!alive) return;
      const current = ++revision;
      win
        .isMaximized()
        .then((max) => {
          if (alive && current === revision) setMaximized(max);
        })
        .catch((error) => console.error("Failed to read window state", error));
    };
    let unlisten: (() => void) | undefined;
    const unsubscribe = async (stop: () => void) => {
      try {
        await stop();
      } catch (error) {
        console.error("Failed to unsubscribe from window resize", error);
      }
    };
    void win.onResized(refresh).then((stop) => {
      if (!alive) return unsubscribe(stop);
      unlisten = stop;
      refresh();
    }).catch((error) => {
      console.error("Failed to subscribe to window resize", error);
      if (alive) refresh();
    });
    return () => {
      alive = false;
      if (unlisten) void unsubscribe(unlisten);
    };
  }, []);

  return {
    maximized,
    close: t("common.close"),
    minimize: t("common.minimize"),
    toggle: t(maximized ? "common.restore" : "common.maximize"),
  };
}

/**
 * 仿 mac 的三色窗口按钮（Windows 自绘标题栏用；macOS 用系统原生红绿灯）。
 * 圆点悬停显示操作符号；绿色圆点随最大化状态切换 + / 还原。
 * 按钮本身会被各标题栏条的拖拽判定排除（button 不在拖拽区）。
 */
export function WindowControls({ className }: { className?: string }) {
  const { maximized, close, minimize, toggle } = useWindowCaptions();

  const buttonClass =
    "group flex h-4 w-4 items-center justify-center rounded-full transition-[filter] hover:brightness-95";
  const glyphClass =
    "pointer-events-none text-[9px] font-bold leading-none text-black/50 opacity-0 transition-opacity group-hover:opacity-100";

  return (
    <div
      className={cx("flex items-center gap-2", className)}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <button
        type="button"
        aria-label={close}
        title={close}
        onClick={() => void getCurrentWindow().close()}
        className={cx(buttonClass, "bg-[#ff5f57]")}
      >
        <span className={glyphClass}>×</span>
      </button>
      <button
        type="button"
        aria-label={minimize}
        title={minimize}
        onClick={() => void getCurrentWindow().minimize()}
        className={cx(buttonClass, "bg-[#febc2e]")}
      >
        <span className={glyphClass}>−</span>
      </button>
      <button
        type="button"
        aria-label={toggle}
        title={toggle}
        onClick={() => void getCurrentWindow().toggleMaximize()}
        className={cx(buttonClass, "bg-[#28c840]")}
      >
        <span className={glyphClass}>{maximized ? "❐" : "+"}</span>
      </button>
    </div>
  );
}

/**
 * Win11 风格的融合窗口控制按钮（Windows "integrated" 标题栏用）。
 * 嵌在 36px 顶栏最右侧，保留 44×36 点击热区与原生关闭红底悬停反馈。
 */
export function WindowsCaptionControls({ className }: { className?: string }) {
  const { maximized, close, minimize, toggle } = useWindowCaptions();

  const baseButton =
    "flex h-9 w-11 shrink-0 cursor-default items-center justify-center transition-colors duration-100";
  const neutralHover =
    "text-foreground-icon-secondary hover:bg-background-secondary-hover hover:text-foreground-icon-primary";

  return (
    <div
      className={cx("flex h-9 shrink-0 items-center", className)}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <span aria-hidden className="mx-1 h-3.5 w-px shrink-0 bg-separator-border/50" />
      <button
        type="button"
        aria-label={minimize}
        title={minimize}
        onClick={() => void getCurrentWindow().minimize()}
        className={cx(baseButton, neutralHover)}
      >
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden>
          <path d="M0 5h10" stroke="currentColor" strokeWidth="1" />
        </svg>
      </button>
      <button
        type="button"
        aria-label={toggle}
        title={toggle}
        onClick={() => void getCurrentWindow().toggleMaximize()}
        className={cx(baseButton, neutralHover)}
      >
        {maximized ? (
          <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden>
            <path d="M2.5 2.5V0.5h7v7H7.5" stroke="currentColor" strokeWidth="1" />
            <rect x="0.5" y="2.5" width="7" height="7" stroke="currentColor" strokeWidth="1" />
          </svg>
        ) : (
          <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden>
            <rect x="0.5" y="0.5" width="9" height="9" stroke="currentColor" strokeWidth="1" />
          </svg>
        )}
      </button>
      <button
        type="button"
        aria-label={close}
        title={close}
        onClick={() => void getCurrentWindow().close()}
        className={cx(
          baseButton,
          "text-foreground-icon-secondary hover:bg-[#e81123] hover:text-white active:bg-[#c50f1f]",
        )}
      >
        <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden>
          <path d="M1 1l8 8M9 1l-8 8" stroke="currentColor" strokeWidth="1" />
        </svg>
      </button>
    </div>
  );
}
