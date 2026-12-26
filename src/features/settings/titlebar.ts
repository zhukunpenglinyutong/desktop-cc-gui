import { IS_WINDOWS, isWeb } from "@/lib/platform";

export type TitlebarStyle = "integrated" | "native" | "mac";

declare global {
  interface Window {
    readonly __CCGUI_APPLIED_TITLEBAR__?: TitlebarStyle;
  }
}

/** 与 Rust 的 applied_titlebar 保持一致，旧配置中的未知值使用融合导航栏。 */
export function normalizeTitlebarStyle(preference?: string): TitlebarStyle {
  return preference === "native" || preference === "mac" ? preference : "integrated";
}

/**
 * 当前标题栏样式（Windows）：
 * - "integrated"（默认）：无装饰窗口 + 顶部单行融合导航栏，左侧显示 CC GUI 图标与标题，
 *   右侧集成 Win11 风格最小化/最大化/关闭按钮。
 * - "mac"：仿 mac 自绘标题栏（无装饰窗口 + 左侧三色按钮）。
 * - "native"：系统原生标题栏。
 * 主窗口在加载页面前注入建窗时的样式。重新挂载或重载页面都不应用待重启的偏好。
 */
export function useTitlebarStyle(): TitlebarStyle {
  if (!IS_WINDOWS || isWeb) return "native";
  return normalizeTitlebarStyle(window.__CCGUI_APPLIED_TITLEBAR__);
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
