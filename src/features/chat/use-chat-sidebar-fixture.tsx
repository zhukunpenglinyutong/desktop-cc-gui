import { vi } from "vitest";
import type { AiChatRepo } from "@/components/application/ai-chat/ai-chat-sidebar";
import type { SessionMeta, Workspace } from "@/lib/ipc";
import { useChatSidebar } from "./use-chat-sidebar";
import { useChatTabs } from "./use-chat-tabs";

// Importing IPC registers settings://changed. Keep this jsdom suite off
// the real web bridge and its reconnect timer.
vi.mock("@/lib/transport", async original => ({
  ...(await original<typeof import("@/lib/transport")>()),
  listen: vi.fn(async () => () => {}),
}));
vi.mock("@/lib/clipboard", () => ({ copyText: vi.fn(async () => true) }));

vi.mock("@/lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/ipc")>()),
  ipc: {
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    // 无工作区时 handleAddWorkspace 会走这条链路：登记目录 + 重读列表。
    addWorkspace: vi.fn(async () => {}),
    setWorkspaceGroup: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    setWorkspacePinned: vi.fn(async () => {}),
    revealInFileManager: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
    // Selecting a session after an accepted refresh reads its history.
    listPlanReviews: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
// 展开真实模块再覆盖：`isWeb` 的真身在 transport、由 platform 再导出，
// 整个 mock 掉会把它的其它导出（含 isWeb）一并抹掉——handleAddWorkspace
// 第一行就读 isWeb，读不到会抛错并被它自己的 try/catch 吞掉，测试就会
// 误判成「没调用 addWorkspace」。
const sidebarPlatform = vi.hoisted(() => ({ isWeb: false }));
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  get isWeb() { return sidebarPlatform.isWeb; },
  pickDirectories: vi.fn(async () => []),
  pickDirectory: vi.fn(async () => null),
}));
// 聚焦助手自带 rAF 重试窗口，单测里只关心语义。
vi.mock("./focus-composer", () => ({ focusComposerWhenVisible: vi.fn() }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const WS: Workspace = {
  id: "w1",
  path: "/ws/a",
  name: "a",
  sortOrder: 0,
  groupId: null,
} as Workspace;

const SESSION: SessionMeta = {
  engine: "codex",
  sessionId: "s-1",
  workspacePath: "/ws/a",
  filePath: "/local/s-1.jsonl",
  fileSize: 1,
  fileMtimeMs: 1,
  title: "local",
  preview: "",
  createdAt: null,
  updatedAt: 1,
  messageCount: 1,
  pinned: false,
  customTitle: null,
};

let captured: AiChatRepo[];
let sidebar: ReturnType<typeof useChatSidebar>;

function Harness() {
  const { activeTabKey } = useChatTabs({ setDialog: () => {} });
  sidebar = useChatSidebar({
    activeTabKey,
    sessionById: new Map(),
    collapseSidebarOnMobile: () => {},
    composerInputRef: { current: null },
    setDialog: () => {},
  });
  captured = sidebar.repos;
  return null;
}

export { WS, SESSION, Harness, captured, sidebar, sidebarPlatform };
