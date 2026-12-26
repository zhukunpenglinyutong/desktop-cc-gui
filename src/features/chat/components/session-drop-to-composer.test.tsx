import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "../store";
import { sessionKey } from "../store/persistence";
import { EMPTY_SESSION } from "../store/stream";
import { ownershipCountsForTests } from "../store/ownership";
import { SESSION_DROP_TO_COMPOSER_EVENT, SplitDragProvider, useSplitDrag } from "../split/drag";
import { ConversationFooter } from "./ConversationFooter";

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
    resolveSessionReference: vi.fn(),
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
  useComposerFileDrop: () => ({ dropRef: useRef(null), isDragOver: false }),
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

function dropSession(session: { engine: string; sessionId: string | null; workspacePath: string }, label = "dragged session") {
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
    actionError: null,
    compactContext: originalCompactContext,
  });
  insertText.mockClear();
  vi.mocked(ipc.resolveSessionReference).mockReset();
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
    vi.mocked(ipc.resolveSessionReference).mockResolvedValue({
      ...DRAGGED, title: "dragged session", filePath: "/home/u/.claude/projects/other-ws/s-dragged.jsonl", exported: false,
    });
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

    await act(async () => dropSession(DRAGGED));

    expect(insertText).toHaveBeenCalledTimes(1);
    expect(insertText).toHaveBeenCalledWith("@/home/u/.claude/projects/other-ws/s-dragged.jsonl ");
    expect(composerInputRef.current.focus).toHaveBeenCalled();
  });

  it("拖的会话还没有转录本文件（待发会话）时不插入任何东西", async () => {
    useChatStore.setState({ sessions: [] });
    await act(async () => {
      root.render(<ConversationFooter {...footerProps()} />);
    });

    await act(async () => dropSession({ ...DRAGGED, sessionId: null }));

    expect(insertText).not.toHaveBeenCalled();
    expect(ipc.resolveSessionReference).not.toHaveBeenCalled();
  });

  it("跨引擎通过 ID 解析无本地路径的会话", async () => {
    const source = { ...DRAGGED, engine: "opencode", sessionId: "ses_sqlite" };
    vi.mocked(ipc.resolveSessionReference).mockResolvedValue({
      ...source, title: "SQLite chat", filePath: "C:/App Data/session-refs/export.txt", exported: true,
    });
    await act(async () => {
      root.render(<ConversationFooter {...footerProps()} />);
    });

    await act(async () => dropSession(source, "SQLite chat"));
    expect(ipc.resolveSessionReference).toHaveBeenCalledWith("opencode", "ses_sqlite", source.workspacePath, "SQLite chat");
    expect(insertText).toHaveBeenCalledWith('@"C:/App Data/session-refs/export.txt" ');
  });

  it("exports an announced session whose first messages have reached the UI before the file", async () => {
    const source = { ...DRAGGED, engine: "codex" };
    const live = [
      { seq: 1, role: "user", text: "Just sent", ts: null },
      { seq: 2, role: "thinking", text: "private reasoning", ts: null },
      { seq: 3, role: "assistant", text: "First reply", ts: null },
    ];
    useChatStore.setState({
      bySession: { "codex/s-dragged": { ...EMPTY_SESSION, streaming: true, messages: live } },
    });
    vi.mocked(ipc.resolveSessionReference)
      .mockRejectedValueOnce(new Error("conversation history not found"))
      .mockResolvedValueOnce({
        ...source, title: "Live chat", filePath: "C:\\Users\\Test User\\session-refs\\live.txt", exported: true,
      });
    await act(async () => root.render(<ConversationFooter {...footerProps()} />));

    await act(async () => dropSession(source, "Live chat"));

    expect(ipc.resolveSessionReference).toHaveBeenNthCalledWith(2,
      "codex", "s-dragged", source.workspacePath, "Live chat",
      [{ role: "user", text: "Just sent" }, { role: "assistant", text: "First reply" }],
    );
    expect(insertText).toHaveBeenCalledWith('@"C:/Users/Test User/session-refs/live.txt" ');
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it.each(["reject", "empty"])("拿不到转录本路径时插入 ID 并显示反馈 (%s)", async (result) => {
    if (result === "reject") {
      vi.mocked(ipc.resolveSessionReference).mockRejectedValue(new Error("missing history"));
    } else {
      vi.mocked(ipc.resolveSessionReference).mockResolvedValue({
        ...DRAGGED, title: "Chat", filePath: "", exported: false,
      });
    }
    await act(async () => root.render(<ConversationFooter {...footerProps()} />));
    await act(async () => dropSession(DRAGGED));
    expect(insertText).toHaveBeenCalledWith("会话 claude/s-dragged ");
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionReferenceUnavailable", { engine: "claude", id: "s-dragged" }));
  });

  it("does not insert a late session reference into a reopened tab with the same key", async () => {
    const lookup = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveSessionReference>>>();
    vi.mocked(ipc.resolveSessionReference).mockReturnValueOnce(lookup.promise);
    await act(async () => root.render(<ConversationFooter {...footerProps()} />));
    await act(async () => dropSession(DRAGGED));
    await act(async () => {
      const chat = useChatStore.getState();
      chat.closeTab(TAB_A.engine, TAB_A.sessionId, WS);
      chat.focusTab(TAB_A.engine, TAB_A.sessionId, WS);
      lookup.resolve({ ...DRAGGED, title: "Chat", filePath: "/tmp/chat.txt", exported: true });
    });
    expect(insertText).not.toHaveBeenCalled();
    expect(ownershipCountsForTests().tabs).toBe(0);
  });

  it("在解析期间切换会话时，引用不会落进另一个输入框", async () => {
    let release!: (value: Awaited<ReturnType<typeof ipc.resolveSessionReference>>) => void;
    vi.mocked(ipc.resolveSessionReference).mockImplementationOnce(() => new Promise((resolve) => { release = resolve; }));
    await act(async () => root.render(<ConversationFooter {...footerProps()} />));
    await act(async () => dropSession(DRAGGED));
    await act(async () => root.render(<ConversationFooter {...footerProps()} active={{ ...TAB_A, sessionId: "replacement" }} />));
    await act(async () => release({ ...DRAGGED, title: "Chat", filePath: "/tmp/chat.txt", exported: true }));
    expect(insertText).not.toHaveBeenCalled();
  });

  it("指针进入输入框时显示会话拖放提示，取消后清除", async () => {
    function Source() {
      const { startDrag } = useSplitDrag();
      return <button onPointerDown={(event) => startDrag({ kind: "session", session: DRAGGED, label: "Drag" }, event)}>Drag</button>;
    }
    await act(async () => root.render(
      <SplitDragProvider><Source /><ConversationFooter {...footerProps()} /></SplitDragProvider>,
    ));
    const zone = container.querySelector("[data-composer-session-drop]");
    const original = Object.getOwnPropertyDescriptor(document, "elementFromPoint");
    Object.defineProperty(document, "elementFromPoint", { configurable: true, value: () => zone });
    try {
      await act(async () => {
        container.querySelector("button")!.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
        window.dispatchEvent(new MouseEvent("pointermove", { clientX: 20 }));
      });
      expect(zone?.textContent).toContain(i18n.t("chat.dropSessionHint"));
      expect(container.querySelector("[data-split-drop-hint]")).toBeNull();
      await act(async () => window.dispatchEvent(new MouseEvent("pointercancel")));
      expect(zone?.textContent).not.toContain(i18n.t("chat.dropSessionHint"));
      expect(ipc.resolveSessionReference).not.toHaveBeenCalled();
    } finally {
      if (original) Object.defineProperty(document, "elementFromPoint", original);
      else Reflect.deleteProperty(document, "elementFromPoint");
    }
  });
});
