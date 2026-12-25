import { useEffect, useState } from "react";

import { ipc } from "@/lib/ipc";
import { IS_WINDOWS, isWeb } from "@/lib/platform";

export type TitlebarStyle = "integrated" | "native" | "mac";

/**
 * 当前标题栏样式（Windows）：
 * - "integrated"（默认）：无装饰窗口 + 顶部单行融合导航栏，左侧显示 CC GUI 图标与标题，
 *   右侧集成 Win11 风格最小化/最大化/关闭按钮。
 * - "mac"：仿 mac 自绘标题栏（无装饰窗口 + 左侧三色按钮）。
 * - "native"：系统原生标题栏。
 * macOS 恒为系统原生红绿灯，这里只会是 "native"。设置改动需重启生效，本 hook 只
 * 负责把已落盘的样式读出来，首次渲染以平台默认出现、随后一次修正。
 */
export function useTitlebarStyle(): TitlebarStyle {
  const [style, setStyle] = useState<TitlebarStyle>(() =>
    IS_WINDOWS && !isWeb ? "integrated" : "native",
  );
  useEffect(() => {
    // 网页访问模式（Windows 浏览器）没有窗口 API，也不该出现自绘按钮。
    if (!IS_WINDOWS || isWeb) return;
    let alive = true;
    ipc
      .getAppSettings()
      .then((settings) => {
        if (!alive) return;
        if (settings.titlebar === "mac") setStyle("mac");
        else if (settings.titlebar === "native") setStyle("native");
        else setStyle("integrated");
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);
  return style;
}

/**
 * 是否要渲染自绘的仿 mac 三色窗口按钮（仅 Windows 桌面 + 仿 mac 标题栏）。
 * 页签条、侧栏条、设置侧栏共用，保持同一套判定。
 */
export function needsWindowControls(style: TitlebarStyle): boolean {
  return IS_WINDOWS && !isWeb && style === "mac";
}

/**
 * 是否要渲染融合式 Win11 窗口按钮与顶栏应用图标（仅 Windows 桌面 + integrated 标题栏）。
 */
export function needsWindowsCaptionControls(style: TitlebarStyle): boolean {
  return IS_WINDOWS && !isWeb && style === "integrated";
}
