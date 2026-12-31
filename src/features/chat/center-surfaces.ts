import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useGitStore } from "@/features/git/store";
import { useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import { sessionKey, useChatStore } from "./store";
import { resolveAttachmentKey } from "./store/attachments";

/**
 * 清掉中心区的非对话面（差异、文件编辑器、浏览器页签、插件页签、插件中心、
 * 任务工作台、版本更新说明）。
 *
 * 文件分栏和对话可以共存，其他面仍互斥。「在视」是各 store 自己的一组布尔量，
 * 互斥全靠调用方维护（页签条的选择器 use-chat-tabs 会完整清场）。侧栏入口、
 * 快捷键、文件树和插件 SDK 这类入口若只清掉其中一部分，就会出现「会话/页签
 * 已经切过去了，画面还停在上一个面」（见 ChatCenterPane.centerSurfaces 的
 * 可见性判定）。对话是兜底面、没有自己的激活标志：清完场后由调用方激活自己
 * 的面（startNewChat / selectSession / openFile / openTab…）。
 */
export function dismissCenterSurfaces(mode?: "keepSplit"): void {
  useGitStore.getState().closeDiff();
  useFilesStore.getState().clearActiveFile(mode);
  useBrowserStore.getState().deactivate();
  usePluginTabsStore.getState().deactivate();
  usePluginHubStore.getState().deactivate();
  useMissionStore.getState().deactivate();
  useReleaseNotesTabStore.getState().deactivate();
}

/** A delayed sidebar action may only dismiss the surface the user was on
 * when they requested it. Changes within that surface need not cancel it. */
export function captureCenterSelection(): () => boolean {
  const read = () => [
    useGitStore.getState().diffView,
    useFilesStore.getState().activeFilePath,
    useFilesStore.getState().fileSplit,
    useBrowserStore.getState().activeId,
    usePluginTabsStore.getState().activeId,
    usePluginHubStore.getState().active,
    useMissionStore.getState().active,
    useReleaseNotesTabStore.getState().active,
  ];
  const before = read();
  const { active, composerAttachmentMoves } = useChatStore.getState();
  return () => {
    if (!read().every((value, index) => value === before[index])) return false;
    const { active: current, composerAttachmentMoves: moves } = useChatStore.getState();
    if (active === current) return true;
    if (!active || !current || active.workspacePath !== current.workspacePath) return false;
    // A first send rekeys the same conversation on either acknowledgement
    // or engine event. Only follow migrations since this request started.
    const from = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const to = sessionKey(current.engine, current.sessionId, current.workspacePath);
    return from === to || resolveAttachmentKey(moves, from, composerAttachmentMoves.seq) === to;
  };
}
