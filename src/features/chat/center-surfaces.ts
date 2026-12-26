import { centerTabRegistry } from "@ccgui/plugin-sdk";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useGitStore } from "@/features/git/store";
import { useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { isBetaFeatureEnabled, useBetaFeaturesStore } from "@/features/settings/beta-features";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";

/**
 * 清掉中心区的非对话面（差异、文件编辑器、浏览器页签、插件页签、插件中心、
 * 任务工作台、版本更新说明）。
 *
 * 中心区同一时刻只允许一个面在视，但「在视」是各 store 自己的一组布尔量，
 * 互斥全靠调用方维护（页签条的选择器 use-chat-tabs 会完整清场）。侧栏入口、
 * 快捷键、文件树和插件 SDK 这类入口若只清掉其中一部分，就会出现「会话/页签
 * 已经切过去了，画面还停在上一个面」（见 ChatCenterPane.centerSurfaces 的
 * 可见性判定）。对话是兜底面、没有自己的激活标志：清完场后由调用方激活自己
 * 的面（startNewChat / selectSession / openFile / openTab…）。
 */
export function dismissCenterSurfaces(): void {
  useGitStore.getState().closeDiff();
  useFilesStore.getState().clearActiveFile();
  useBrowserStore.getState().deactivate();
  usePluginTabsStore.getState().deactivate();
  usePluginHubStore.getState().deactivate();
  useMissionStore.getState().deactivate();
  useReleaseNotesTabStore.getState().deactivate();
}

/** 对话中心面当前是否实际可见：无其他有效中心面覆盖，且页面未隐藏。
 *  浏览器、任务工作台与插件页签沿用 use-chat-tabs 的启用/注册过滤规则，
 *  避免已停用的内测页签或已卸载插件把对话误判为被遮挡。 */
export function isChatSurfaceInView(): boolean {
  if (typeof document !== "undefined" && (document.hidden || document.visibilityState === "hidden")) {
    return false;
  }
  if (useGitStore.getState().diffView !== null) return false;
  if (useFilesStore.getState().activeFilePath !== null) return false;
  if (isBetaFeatureEnabled("newBrowser") && useBrowserStore.getState().activeId !== null) {
    return false;
  }
  const activePluginTabId = usePluginTabsStore.getState().activeId;
  if (activePluginTabId !== null && centerTabRegistry.get(activePluginTabId) !== undefined) {
    return false;
  }
  if (usePluginHubStore.getState().active) return false;
  if (isBetaFeatureEnabled("missionWorkbench") && useMissionStore.getState().active) {
    return false;
  }
  if (useReleaseNotesTabStore.getState().active) return false;
  return true;
}

/** 订阅「对话面重新变为实际可见」的边沿事件（其他中心面退出、内测/插件变化、
 *  页面从隐藏恢复可见），用于在回到聊天面或分屏时清理当前在视会话的未读标记。 */
export function subscribeChatSurfaceReturn(listener: () => void): () => void {
  let wasInView = isChatSurfaceInView();
  const onStoreChange = () => {
    const nowInView = isChatSurfaceInView();
    const returned = !wasInView && nowInView;
    wasInView = nowInView;
    if (returned) listener();
  };
  const onVisibilityChange = () => {
    const nowInView = isChatSurfaceInView();
    wasInView = nowInView;
    if (nowInView) listener();
  };
  const unsubs = [
    useGitStore.subscribe(onStoreChange),
    useFilesStore.subscribe(onStoreChange),
    useBrowserStore.subscribe(onStoreChange),
    usePluginTabsStore.subscribe(onStoreChange),
    usePluginHubStore.subscribe(onStoreChange),
    useMissionStore.subscribe(onStoreChange),
    useReleaseNotesTabStore.subscribe(onStoreChange),
    useBetaFeaturesStore.subscribe(onStoreChange),
    centerTabRegistry.subscribe(onStoreChange),
  ];
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibilityChange);
    unsubs.push(() => document.removeEventListener("visibilitychange", onVisibilityChange));
  }
  return () => {
    for (const unsub of unsubs) unsub();
  };
}

/** A delayed sidebar action may only dismiss the surface the user was on
 * when they requested it. Changes within that surface need not cancel it. */
export function captureCenterSelection(): () => boolean {
  const read = () => [
    useGitStore.getState().diffView,
    useFilesStore.getState().activeFilePath,
    useBrowserStore.getState().activeId,
    usePluginTabsStore.getState().activeId,
    usePluginHubStore.getState().active,
    useMissionStore.getState().active,
    useReleaseNotesTabStore.getState().active,
  ];
  const before = read();
  return () => read().every((value, index) => value === before[index]);
}
