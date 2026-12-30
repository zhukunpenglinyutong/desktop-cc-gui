/** composer CLI 菜单选项过滤(纯函数便于单测):
 *  - 关闭的引擎不出现;
 *  - 确认未安装的引擎不出现;还在查找或查找失败的保留并附说明,发送时后端会再找;
 *  - 接管工作区(allowedEngines 非 null,由 workspace-ui 桥提供)只留列表内
 *    的 CLI,可用态按列表内与否,不按本机 `command -v`。 */
import { workspaceAllowedEngines } from "../workspace-ui-bridge";
import type { EngineInfo } from "@/lib/ipc";
import { detectionNoteKey, mayBeInstalled } from "@/lib/engine-availability";
import { orderByStoredKeys } from "@/lib/cli-nav-order";

export interface EngineOption {
  id: string;
  label: string;
  available: boolean;
  disabled: boolean;
  disabledReason: string;
  /** Short note next to the name while the CLI is not found (yet). */
  note?: string;
}

export function filterEngineOptions(
  engines: EngineInfo[],
  allowedEngines: string[] | null,
  t: (key: string) => string,
): EngineOption[] {
  const allowed = allowedEngines === null ? null : new Set(allowedEngines);
  return engines.flatMap((e) => {
    if (!e.enabled) return [];
    if (allowed && !allowed.has(e.id)) return [];
    const delegated = allowed !== null;
    if (!delegated && !mayBeInstalled(e)) return [];
    const noteKey = delegated ? null : detectionNoteKey(e);
    return [
      {
        id: e.id,
        label: t(`settings.engines.${e.id}`),
        available: delegated || e.available,
        disabled: false,
        disabledReason: t("chat.engineNotInstalled"),
        ...(noteKey && { note: t(noteKey) }),
      },
    ];
  });
}

/** Picker order follows the settings CLI 管理 rail's drag order (same
 *  localStorage list, keyed "cli:<engineId>"); engines missing from the
 *  stored list keep their registry order at the end. */
export function orderEngineOptions(
  options: EngineOption[],
  cliNavOrder: string[],
): EngineOption[] {
  return orderByStoredKeys(
    options.map((option) => ({ key: `cli:${option.id}`, option })),
    cliNavOrder,
  ).map((entry) => entry.option);
}

export function workspaceEngineOptions(
  engines: EngineInfo[],
  workspacePath: string,
  t: (key: string) => string,
): EngineOption[] {
  return filterEngineOptions(engines, workspaceAllowedEngines(workspacePath), t);
}
