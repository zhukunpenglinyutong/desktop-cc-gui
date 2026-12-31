import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { BROWSER_TAB_PREFIX, useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import {
  MISSION_WORKBENCH_TAB_KEY,
  resetMissionStore,
  useMissionStore,
} from "@/features/mission/store";
import { PLUGIN_HUB_TAB_KEY, usePluginHubStore } from "@/features/plugins/hub/store";
import { useBetaFeaturesStore } from "@/features/settings/beta-features";
import { RELEASE_NOTES_TAB_KEY, useReleaseNotesTabStore } from "@/features/update/notes-tab";
import i18n from "@/lib/i18n";
import { useChatStore } from "./store";
import { useChatTabs, type UseChatTabsResult } from "./use-chat-tabs";
import type { SessionTabItem } from "./components/SessionTab";

/**
 * 内测入口（设置 → 其他 → 内测功能）的展示 gate：关闭时浏览器/任务工作台
 * 页签与中心面整体隐藏；开启（或中途切换）时立即出现。
 */

// React 18's act() requires this flag to be set by the test environment.
declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const BROWSER_TAB = { id: "b1", url: "https://example.com", title: "Example" };

function Probe() {
  const {
    tabItems,
    activeTabKey,
    browserTabs,
    activeBrowserId,
    pluginHubOpen,
    pluginHubActive,
    missionOpen,
    missionActive,
    notesOpen,
    notesActive,
  } = useChatTabs({ setDialog: () => {} });
  // 未读标记只挂在版本更新页签上；页签条按公共 SessionTabItem 渲染，这里也按它读。
  const notesTab: SessionTabItem | undefined = tabItems.find(
    (item) => item.key === RELEASE_NOTES_TAB_KEY,
  );
  const notesUnread = notesTab?.unread ?? "";
  return (
    <div>
      <span data-testid="keys">{tabItems.map((item) => item.key).join(",")}</span>
      <span data-testid="labels">{tabItems.map((item) => item.label).join("|")}</span>
      <span data-testid="active">{activeTabKey ?? ""}</span>
      <span data-testid="browser-count">{String(browserTabs.length)}</span>
      <span data-testid="browser-active">{activeBrowserId ?? ""}</span>
      <span data-testid="hub-open">{String(pluginHubOpen)}</span>
      <span data-testid="hub-active">{String(pluginHubActive)}</span>
      <span data-testid="mission-open">{String(missionOpen)}</span>
      <span data-testid="mission-active">{String(missionActive)}</span>
      <span data-testid="notes-open">{String(notesOpen)}</span>
      <span data-testid="notes-active">{String(notesActive)}</span>
      <span data-testid="notes-unread">{notesUnread}</span>
    </div>
  );
}

function text(id: string): string {
  return document.querySelector(`[data-testid="${id}"]`)?.textContent ?? "";
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  useChatStore.setState({
    active: null,
    openTabs: [],
    sessions: [],
    unseen: {},
    streamingByKey: {},
  });
  useBrowserStore.setState({ tabs: [BROWSER_TAB], activeId: BROWSER_TAB.id });
  resetMissionStore();
  useMissionStore.setState({ open: true, active: true });
  usePluginHubStore.setState({ open: false, active: false, view: "market" });
  useReleaseNotesTabStore.setState({ open: false, active: false, unreadVersion: undefined });
  useBetaFeaturesStore.setState({ features: {} });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  useBrowserStore.setState({ tabs: [], activeId: null });
  resetMissionStore();
  usePluginHubStore.setState({ open: false, active: false, view: "market" });
  useReleaseNotesTabStore.setState({ open: false, active: false });
});

function render() {
  act(() => root.render(<Probe />));
}

describe("useChatTabs beta entry gate", () => {
  it("hides browser and mission tabs while the beta entries are off", () => {
    render();
    expect(text("keys")).toBe("");
    expect(text("browser-count")).toBe("0");
    expect(text("browser-active")).toBe("");
    expect(text("mission-open")).toBe("false");
    expect(text("mission-active")).toBe("false");
    expect(text("active")).toBe("");
  });

  it("shows the browser tab once its switch is on and keeps the hidden mission entry off", () => {
    useBetaFeaturesStore.setState({
      features: { newBrowser: true, missionWorkbench: true },
    });
    render();
    // 任务工作台入口内测暂不放开（beta-features.ts 里已注释）：即使设置里
    // 存了 true，页签与中心面也不出现。恢复时把这里改回两个页签都出现。
    expect(text("keys")).toBe(`${BROWSER_TAB_PREFIX}b1`);
    expect(text("keys")).not.toContain(MISSION_WORKBENCH_TAB_KEY);
    expect(text("browser-count")).toBe("1");
    expect(text("browser-active")).toBe("b1");
    expect(text("mission-open")).toBe("false");
    expect(text("mission-active")).toBe("false");
    expect(text("active")).toBe(`${BROWSER_TAB_PREFIX}b1`);
  });

  it("reacts to a flag flip without remounting", () => {
    render();
    expect(text("keys")).toBe("");
    act(() => {
      useBetaFeaturesStore.setState({ features: { newBrowser: true } });
    });
    expect(text("keys")).toBe(`${BROWSER_TAB_PREFIX}b1`);
    act(() => {
      useBetaFeaturesStore.setState({ features: { newBrowser: false } });
    });
    expect(text("keys")).toBe("");
  });

  it("shows the plugin hub tab without any beta flag and routes the active key to it", () => {
    useMissionStore.setState({ open: true, active: false });
    act(() => {
      usePluginHubStore.setState({ open: true, active: true, view: "market" });
    });
    render();
    expect(text("keys")).toBe(PLUGIN_HUB_TAB_KEY);
    expect(text("hub-open")).toBe("true");
    expect(text("hub-active")).toBe("true");
    expect(text("active")).toBe(PLUGIN_HUB_TAB_KEY);
  });

  it("shows the auto-opened release-notes tab last and routes the active key to it", () => {
    // 更新检查发现新版本：页签自己挂在条尾，且不抢已在视的插件中心。
    usePluginHubStore.setState({ open: true, active: true, view: "market" });
    useReleaseNotesTabStore.setState({ open: true, active: true });
    render();
    expect(text("keys")).toBe(`${PLUGIN_HUB_TAB_KEY},${RELEASE_NOTES_TAB_KEY}`);
    expect(text("notes-open")).toBe("true");
    expect(text("notes-active")).toBe("true");
    expect(text("active")).toBe(PLUGIN_HUB_TAB_KEY);

    act(() => {
      usePluginHubStore.setState({ active: false });
    });
    expect(text("active")).toBe(RELEASE_NOTES_TAB_KEY);
  });

  it("marks the release-notes tab unread until the user closes it", () => {
    // 升级后首启（upgrade-announcement.ts）：页签带未读标记，关掉即已读。
    useReleaseNotesTabStore.getState().announceNewVersion("1.0.9");
    render();
    expect(text("notes-unread")).toBe(i18n.t("changelog.newVersion"));

    act(() => {
      useReleaseNotesTabStore.getState().close();
    });
    expect(text("notes-unread")).toBe("");
    expect(text("keys")).toBe("");
  });
});

describe("tab selection and close handlers", () => {
  let handlersRef: { current: UseChatTabsResult | null } = { current: null };

  function HandlersProbe() {
    handlersRef.current = useChatTabs({ setDialog: () => {} });
    return null;
  }

  it("targets the focused tab without hiding the other half of a file split", () => {
    const path = "/w/notes.ts";
    const chat = { engine: "claude", sessionId: "1", workspacePath: "/w" };
    const previous = useFilesStore.getState();
    const { focusTab } = useChatStore.getState();
    useChatStore.setState({ openTabs: [chat], active: chat, focusTab: () => {} });
    useFilesStore.setState({
      openFiles: [path], activeFilePath: path, fileSplit: { side: "left", focus: "editor" },
      fileStates: { [path]: { path, loading: false, error: null, loadNonce: 0, content: null } },
    });
    try {
      act(() => root.render(<HandlersProbe />));
      expect(handlersRef.current?.activeTabKey).toBe("file:" + path);
      act(() => handlersRef.current?.handleTabSelect("claude/1"));
      expect(handlersRef.current?.activeTabKey).toBe("claude/1");
      expect(handlersRef.current?.activeFilePath).toBe(path);
      act(() => handlersRef.current?.handleTabSelect("file:" + path));
      expect(useFilesStore.getState().fileSplit).toEqual({ side: "left", focus: "editor" });
      act(() => useFilesStore.getState().focusFileSplit("chat"));
      expect(handlersRef.current?.activeTabKey).toBe("claude/1");
      act(() => handlersRef.current?.handleTabSelect(PLUGIN_HUB_TAB_KEY));
      expect(useFilesStore.getState().fileSplit).toBeNull();
      expect(handlersRef.current?.activeFilePath).toBeNull();
    } finally {
      act(() => {
        useFilesStore.setState(previous, true);
        useChatStore.setState({ focusTab });
      });
    }
  });

  it("closes tabs to the left and to the right of target session tab", () => {
    useChatStore.setState({
      openTabs: [
        { engine: "claude", sessionId: "1", workspacePath: "/w" },
        { engine: "claude", sessionId: "2", workspacePath: "/w" },
        { engine: "claude", sessionId: "3", workspacePath: "/w" },
      ],
      active: { engine: "claude", sessionId: "2", workspacePath: "/w" },
    });

    act(() => root.render(<HandlersProbe />));
    expect(handlersRef.current?.tabItems.map((t) => t.key)).toEqual([
      "claude/1",
      "claude/2",
      "claude/3",
    ]);

    // Close tabs to the left of s2 -> s1 is closed
    act(() => {
      handlersRef.current?.handleTabCloseLeft("claude/2");
    });
    expect(useChatStore.getState().openTabs.map((t) => t.sessionId)).toEqual(["2", "3"]);

    // Close tabs to the right of s2 -> s3 is closed
    act(() => {
      handlersRef.current?.handleTabCloseRight("claude/2");
    });
    expect(useChatStore.getState().openTabs.map((t) => t.sessionId)).toEqual(["2"]);
  });

  it("close inactive preserves the specified target tab", () => {
    useChatStore.setState({
      openTabs: [
        { engine: "claude", sessionId: "1", workspacePath: "/w" },
        { engine: "claude", sessionId: "2", workspacePath: "/w" },
        { engine: "claude", sessionId: "3", workspacePath: "/w" },
      ],
      active: { engine: "claude", sessionId: "1", workspacePath: "/w" },
    });

    act(() => root.render(<HandlersProbe />));

    // Right-clicked s3 to close inactive (others) -> s3 is preserved even though active was s1
    act(() => {
      handlersRef.current?.handleTabCloseInactive("claude/3");
    });
    expect(useChatStore.getState().openTabs.map((t) => t.sessionId)).toEqual(["3"]);
  });
  it("does not close tabs when the target tab is not found in openTabs", () => {
    useChatStore.setState({
      openTabs: [
        { engine: "claude", sessionId: "1", workspacePath: "/w" },
        { engine: "claude", sessionId: "2", workspacePath: "/w" },
      ],
      active: { engine: "claude", sessionId: "1", workspacePath: "/w" },
    });

    act(() => root.render(<HandlersProbe />));

    act(() => {
      handlersRef.current?.handleTabCloseInactive("claude/non-existent");
    });
    // Defensive guard: must not degrade to Close All
    expect(useChatStore.getState().openTabs.map((t) => t.sessionId)).toEqual(["1", "2"]);
  });
});

/** 分支页签的标题。
 *
 *  分叉是**点击即落盘**的：后端在 `fork_session` 里就写好继承过来的转录本并
 *  登记 `sessions` 行，所以分支页签从出现的第一刻起就有 meta，标题走
 *  `customTitle`（后端存下的「<来源标题> (fork #N)」——编号要去重，后缀语言
 *  中立，故由后端拼；早先前端拼「· 分支」的做法已废弃）。 */
describe("useChatTabs branch tab label", () => {
  const BRANCH = {
    engine: "claude",
    sessionId: "8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d",
    workspacePath: "/ws",
  };

  it("distinguishes an indexed chat with no title from a pending tab", () => {
    useChatStore.setState({
      openTabs: [BRANCH, { ...BRANCH, sessionId: null }],
      sessions: [{
        ...BRANCH, title: "", customTitle: null, preview: "", messageCount: 1,
        pinned: false, createdAt: null, updatedAt: null, filePath: "", fileSize: 1, fileMtimeMs: 1,
      }],
    });
    render();
    expect(text("labels")).toBe(`${i18n.t("chat.untitledSession")}|${i18n.t("chat.newChat")}`);
  });

  it("uses the branch title the backend stored, not 新对话", () => {
    useChatStore.setState({
      openTabs: [BRANCH],
      sessions: [
        {
          engine: "claude",
          sessionId: BRANCH.sessionId,
          workspacePath: "/ws",
          title: "数学",
          // 后端按 `<来源标题> (fork #N)` 生成并写进 custom_title。
          customTitle: "数学 (fork #1)",
        } as never,
      ],
    });
    render();

    // customTitle 优先于 title（否则会显示来源会话的名字，看不出这是分支）。
    expect(text("labels")).toBe("数学 (fork #1)");
    expect(text("labels")).not.toBe(i18n.t("chat.newChat"));
  });
});
