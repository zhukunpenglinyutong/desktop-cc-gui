import type { Messages } from "@/i18n/zh";
import type { AppSettings } from "@/lib/ipc";
import { isMacPlatform } from "./shortcuts";

/**
 * 快捷键元数据单一事实源：动作 id ↔ 设置字段 ↔ 默认键位 ↔ i18n 标签 ↔ 分组。
 * 设置页（ShortcutsSection）与指引弹窗（ShortcutsGuideModal）都读这张表；
 * 新功能落地时在这里加一行即可开放键位绑定。
 *
 * 动作的执行有两类：
 * - 组件作用域动作（终端、侧栏搜索、保存文件等）：组件挂载时通过
 *   registerShortcutHandler(actionId, handler) 注册回调；
 * - 命令动作（commandId）：dispatcher 直接运行 commandRegistry 里同名命令，
 *   命令面板与快捷键共用一份动作定义。
 */

export type ShortcutSettingKey = Exclude<Extract<keyof AppSettings, `${string}Shortcut`>, "composerSendShortcut">;
export type ShortcutCategory = "sessions" | "app" | "panels" | "editor" | "view";

export interface ShortcutAction {
  id: string;
  setting: ShortcutSettingKey;
  category: ShortcutCategory;
  /** i18n key（shortcuts.actions.*） */
  labelKey: string;
  /** macOS 默认键位；null = 默认不绑定 */
  defaultMac: string | null;
  /** 非 macOS 默认键位；缺省 = 与 defaultMac 相同 */
  defaultOther?: string | null;
  /** 无组件 handler 时 dispatcher 运行的 commandRegistry 命令 id */
  commandId?: string;
  /** 焦点在编辑区时不触发（如 interrupt 默认 ctrl+c 与复制冲突） */
  editableGuard?: boolean;
  /** 允许按住重复触发（缩放类） */
  allowRepeat?: boolean;
}

function binding(
  id: keyof Messages["shortcuts"]["actions"],
  category: ShortcutCategory,
  defaultMac: string,
  options?: Pick<ShortcutAction, "defaultOther" | "commandId" | "editableGuard" | "allowRepeat">,
): ShortcutAction {
  // Zoom settings predate their command names. All other keys follow the id.
  const setting: ShortcutSettingKey = id === "zoomIn" ? "increaseUiScaleShortcut"
    : id === "zoomOut" ? "decreaseUiScaleShortcut"
    : id === "zoomReset" ? "resetUiScaleShortcut"
    : `${id}Shortcut`;
  return { id, setting, category, labelKey: `shortcuts.actions.${id}`, defaultMac, ...options };
}

export const shortcutActions = [
  binding("newSession", "sessions", "cmd+n"),
  binding("interrupt", "sessions", "ctrl+c", { defaultOther: "ctrl+shift+c", editableGuard: true }),
  binding("commandPalette", "app", "cmd+k"),
  binding("sidebarSearch", "app", "cmd+l"),
  binding("chatSearch", "app", "cmd+f"),
  binding("closeTab", "app", "cmd+w"),
  binding("openSettings", "app", "cmd+,", { commandId: "builtin:openSettings" }),
  binding("toggleSidebar", "panels", "cmd+b", { commandId: "builtin:toggleSidebar" }),
  binding("toggleSidePanel", "panels", "cmd+shift+e", { commandId: "builtin:toggleSidePanel" }),
  binding("toggleTerminal", "panels", "cmd+j"),
  binding("saveFile", "editor", "cmd+s"),
  binding("zoomIn", "view", "cmd+=", { allowRepeat: true }),
  binding("zoomOut", "view", "cmd+-", { allowRepeat: true }),
  binding("zoomReset", "view", "cmd+0"),
];

export const shortcutCategories = [...new Set(shortcutActions.map(action => action.category))];

export function defaultShortcutFor(action: ShortcutAction): string | null {
  if (isMacPlatform()) return action.defaultMac;
  return action.defaultOther !== undefined
    ? action.defaultOther
    : action.defaultMac;
}

/** 有效键位：设置值优先；设置为 null/undefined 时回退到默认键位。
 *  「清空」语义由设置页写成空字符串实现 —— 空字符串视为不绑定。 */
export function resolveShortcut(
  action: ShortcutAction,
  values: Partial<Record<ShortcutSettingKey, string | null>>,
): string | null {
  const configured = values[action.setting];
  if (configured === "") return null;
  return configured ?? defaultShortcutFor(action);
}
