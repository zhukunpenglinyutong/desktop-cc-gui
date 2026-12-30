import { commandRegistry } from "@ccgui/plugin-sdk";
import { listenSettingsChanged } from "@/lib/events";
import { resolveShortcut, shortcutActions } from "./actions";
import { registerKeydownHandler } from "./dispatcher";
import {
  isEditableShortcutTarget,
  isMacPlatform,
  matchesModifiers,
  normalizeShortcutKey,
  parseShortcut,
  type ShortcutDefinition,
} from "./shortcuts";
import { useShortcutsStore } from "./store";

/**
 * 快捷键绑定运行时。startShortcutRuntime() 在 App 挂载时调用一次：
 * 向全局 dispatcher 注册一个 handler，按键时按 shortcutActions 表序匹配
 * 有效键位（设置值优先，缺省回退默认），命中后执行该动作已注册的组件
 * handler，无组件 handler 时运行其 commandRegistry 命令。
 */

export type ShortcutHandler = () => void;

const handlers = new Map<string, Set<ShortcutHandler>>();

/** 组件作用域动作在此注册回调（终端、侧栏搜索、编辑器保存等）。
 *  同一动作可有多个注册者（如每个编辑器实例），全部调用、各自自检。 */
export function registerShortcutHandler(
  actionId: string,
  handler: ShortcutHandler,
): () => void {
  let set = handlers.get(actionId);
  if (!set) {
    set = new Set();
    handlers.set(actionId, set);
  }
  set.add(handler);
  return () => {
    set.delete(handler);
    if (set.size === 0) handlers.delete(actionId);
  };
}

// Bindings depend on settings and platform. Handlers can mount, unmount
// or override a command independently, so resolve those at dispatch time.
function indexBindings(values: ReturnType<typeof useShortcutsStore.getState>["values"]) {
  type Binding = { action: typeof shortcutActions[number]; parsed: ShortcutDefinition };
  const keys = new Map<string, Binding[]>();
  for (const action of shortcutActions) {
    const parsed = parseShortcut(resolveShortcut(action, values));
    if (!parsed) continue;
    const list = keys.get(parsed.key) ?? [];
    list.push({ action, parsed });
    keys.set(parsed.key, list);
  }
  return { keys, values, isMac: isMacPlatform() };
}

let started = false;

export function startShortcutRuntime(): () => void {
  if (started) return () => {};
  started = true;

  void useShortcutsStore.getState().reload();
  let cancelled = false;
  let unlistenSettings: (() => void) | undefined;
  void listenSettingsChanged(() => void useShortcutsStore.getState().reload()).then(
    (unlisten) => {
      if (cancelled) unlisten();
      else unlistenSettings = unlisten;
    },
  );

  let index: ReturnType<typeof indexBindings> | undefined;
  const unregisterKeydown = registerKeydownHandler((event) => {
    const values = useShortcutsStore.getState().values;
    const key = normalizeShortcutKey(event.key);
    if (!key) return;
    if (!index || index.values !== values || index.isMac !== isMacPlatform()) index = indexBindings(values);
    const matches = index.keys.get(key);
    if (!matches) return;
    for (const { action, parsed } of matches) {
      if (!matchesModifiers(event, parsed, index.isMac)) continue;
      if (event.repeat && !action.allowRepeat) continue;
      if (
        action.editableGuard &&
        (isEditableShortcutTarget(event.target) ||
          isEditableShortcutTarget(document.activeElement))
      ) {
        continue;
      }
      const local = handlers.get(action.id);
      const command = action.commandId
        ? commandRegistry.get(action.commandId)
        : undefined;
      if (!local && !command) continue;
      event.preventDefault();
      if (local) {
        for (const handler of Array.from(local)) handler();
      } else {
        command?.run();
      }
      return;
    }
  });

  return () => {
    cancelled = true;
    unlistenSettings?.();
    unregisterKeydown();
    started = false;
  };
}
