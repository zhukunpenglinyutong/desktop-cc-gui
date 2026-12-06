import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { sessionKey } from "../store/persistence";
import { EMPTY_SESSION } from "../store/stream";
import { SESSION_DROP_TO_COMPOSER_EVENT } from "../split/drag";
import { ConversationFooter } from "./ConversationFooter";

/**
 * 侧边栏会话拖到输入框：插入一条 `@` 路径引用，不是真的复制聊天记录
 * 文件。drag.tsx 的指针拖拽落点检测不在这里测——那是纯 DOM 几何计算，
 * 这里只测 ConversationFooter 收到事件后的反应：找到会话、取它的转录
 * 本路径、插入引用；找不到就什么都不做。
 */

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    archiveSession: vi.fn(async () => {}),
    restoreSession: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    loadRemoteSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    deleteSession: vi.fn(async () => {}),
    deleteRemoteSession: vi.fn(async () => {}),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
vi.mock("@/components/application/ai-chat/ai-chat-composer", () => ({
  Composer: () => null,
  StatusBar: () => null,
}));
vi.mock("@/components/application/ai-chat/message-queue", () => ({
  MessageQueue: () => null,
}));
vi.mock("@/features/plugins/boundary/composer-slot-extras", () => ({
  ComposerSlotExtras: () => null,
}));
vi.mock("./RunStatusStrip", () => ({ RunStatusStrip: () => null }));
vi.mock("./QuestionDock", () => ({
  QuestionDock: () => null,
  usePendingQuestion: () => null,
}));
vi.mock("./PlanReviewDock", () => ({
  PlanReviewDock: () => null,
  usePendingPlanReview: () => null,
}));
// 让组件自己的 `ref={dropRef}` 正常接管——React 渲染后会把真实挂载的
// DOM 节点写进 dropRef.current，覆盖掉这里给的初始值。所以派发事件时
// 不能揪着这个初始对象发，要从渲染后的 container 里查真正挂载的那个
// 节点（跟 drag.tsx 用 document.elementFromPoint 找到的是同一个节点）。
vi.mock("./use-composer-file-drop", () => ({
  useComposerFileDrop: () => ({ dropRef: { current: null }, isDragOver: false }),
}));

const WS = "/tmp/ws";
const TAB_A = { engine: "claude", sessionId: "s-a", workspacePath: WS };
const DRAGGED = { engine: "claude", sessionId: "s-dragged", workspacePath: "/tmp/other-ws" };
const KEY_A = sessionKey(TAB_A.engine, TAB_A.sessionId, TAB_A.workspacePath);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const originalCompactContext = useChatStore.getState().compactContext;
const insertText = vi.fn();
const composerInputRef = { current: { focus: vi.fn(), insertText, openSlashPicker: vi.fn() } };

function footerProps() {
  return {
    active: TAB_A,
    workspaces: [],
    queue: [],
    onRemoveQueued: () => {},
    onMoveQueued: () => {},
    onSendQueuedNow: () => {},
    imageError: null,
    branchError: null,
    onDismissImageError: () => {},
    onDismissBranchError: () => {},
    images: [],
    previews: {},
    onRemoveImage: () => {},
    draft: "",
    onDraftChange: () => {},
    onSubmit: () => {},
    sendShortcut: "enter" as const,
    onStop: () => {},
    streaming: false,
    noEnabledEngines: false,
    composerInputRef,
    addMenu: null,
    cliMenu: null,
    permissionMenu: null,
    supportsImages: false,
    onPasteImages: () => {},
    sessionUsage: undefined,
    contextMax: 100,
    branch: undefined,
    branches: undefined,
    branchRepoName: undefined,
    onBranchSelect: () => {},
    startNewChat: () => {},
  };
}

function dropSession(session: typeof DRAGGED, label = "dragged session") {
  const el = container.querySelector("[data-composer-session-drop]");
  if (!el) throw new Error("drop zone not mounted");
  el.dispatchEvent(
    new CustomEvent(SESSION_DROP_TO_COMPOSER_EVENT, { detail: { session, label } }),
  );
}

beforeEach(async () => {
  localStorage.clear();
  await i18n.changeLanguage("zh");
  useChatStore.setState({
    openTabs: [TAB_A],
    active: TAB_A,
    bySession: { [KEY_A]: { ...EMPTY_SESSION } },
    streamingByKey: {},
    sessions: [],
    compactContext: originalCompactContext,
  });
  insertText.mockClear();
  composerInputRef.current.focus.mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  useChatStore.setState({ compactContext: originalCompactContext });
  vi.restoreAllMocks();
});

describe("侧边栏会话拖到输入框", () => {
  it("插入一条 @ 路径引用，不复制聊天记录文件内容", async () => {
    useChatStore.setState({
      sessions: [
        {
          engine: DRAGGED.engine,
          sessionId: DRAGGED.sessionId,
          workspacePath: DRAGGED.workspacePath,
          filePath: "/home/u/.claude/projects/other-ws/s-dragged.jsonl",
          fileSize: 0,
          fileMtimeMs: 0,
          title: "",
          preview: "",
          createdAt: null,
          updatedAt: null,
          messageCount: 0,
          pinned: false,
          customTitle: null,
        },
      ],
    });
    await act(async () => {
      root.render(<ConversationFooter {...footerProps()} />);
    });

    act(() => dropSession(DRAGGED));

    expect(insertText).toHaveBeenCalledTimes(1);
    const inserted = insertText.mock.calls[0][0] as string;
    // @ 引用指向磁盘上的真实路径——模型按需读取，这里不应该出现任何
    // 聊天记录的文本内容，只有一个路径引用。
    expect(inserted).toContain("@/home/u/.claude/projects/other-ws/s-dragged.jsonl");
    expect(composerInputRef.current.focus).toHaveBeenCalled();
  });

  it("拖的会话还没有转录本文件（待发会话）时不插入任何东西", async () => {
    useChatStore.setState({ sessions: [] });
    await act(async () => {
      root.render(<ConversationFooter {...footerProps()} />);
    });

    act(() => dropSession(DRAGGED));

    expect(insertText).not.toHaveBeenCalled();
  });

  it("拖的会话在列表里但 filePath 是空字符串时也不插入", async () => {
    useChatStore.setState({
      sessions: [
        {
          engine: DRAGGED.engine,
          sessionId: DRAGGED.sessionId,
          workspacePath: DRAGGED.workspacePath,
          filePath: "",
          fileSize: 0,
          fileMtimeMs: 0,
          title: "",
          preview: "",
          createdAt: null,
          updatedAt: null,
          messageCount: 0,
          pinned: false,
          customTitle: null,
        },
      ],
    });
    await act(async () => {
      root.render(<ConversationFooter {...footerProps()} />);
    });

    act(() => dropSession(DRAGGED));

    expect(insertText).not.toHaveBeenCalled();
  });
});
