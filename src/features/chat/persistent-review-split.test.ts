import { conversationIpc } from "./chat-ipc-test-fixture";
import { resetTurn } from "./chat-turn-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import {
  installSplitSync, openSessionBeside, paneIdForSession, sessionFromThreadId, SPLIT_LAYOUT_KEY, useSplitStore,
} from "./split/store";
import { listPanes, parsePersistedLayout } from "./split/tree";
import { useChatStore } from "./store";
import { readPersistedActive, readPersistedTabs, sessionKey } from "./store/persistence";
import { restoreCodexPermission } from "./store/permissions";
import { unregisterRunLifecycle } from "./store/engine-events";
import { EMPTY_SESSION, runRouting, untrackRun } from "./store/stream";

vi.mock("@/lib/platform", async original => ({
  ...await original<typeof import("@/lib/platform")>(),
  isWeb: false,
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...conversationIpc(),
    isSessionEffortPending: vi.fn(() => false),
    rememberSessionProvider: vi.fn(async () => {}),
    computerUseSetActive: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
  },
}));

const get = useChatStore.getState;
const split = useSplitStore.getState;
const engine = "codex";
const a = { engine, sessionId: "shared", workspacePath: "/read-only" };
const b = { ...a, workspacePath: "/full-access" };
const c = { ...a, sessionId: "other" };
const rightKey = sessionKey(engine, c.sessionId, c.workspacePath);

beforeEach(() => {
  useSplitStore.setState({ root: null, focusedPaneId: null });
  resetTurn({
    active: a, openTabs: [a, b, c], activeEngine: engine, permission: "auto",
    models: { codex: "standard" }, efforts: { codex: "medium" }, providers: {},
    engines: [{ id: engine, available: true, enabled: true, supportsImages: true, permissions: ["manual", "bypass"] }],
    drafts: {}, composerAttachments: {}, sessions: [], archivedSessionKeys: {}, restoredSessionKeys: {}, actionError: null,
  });
  vi.mocked(ipc.sendMessage).mockImplementation(async request => ({ runId: request.runId!, sessionId: request.sessionId }));
  get().setPermission("manual", a);
  get().setPermission("bypass", b);
  installSplitSync();
});

afterEach(() => {
  for (const id of runRouting.keys()) {
    unregisterRunLifecycle(id);
    untrackRun(id);
  }
});

it.each(["open", "restore"])("keeps the original workspace in a split pane through %s, focus and send", async path => {
  openSessionBeside(c, "right");
  expect(get().active).toMatchObject(c);
  if (path === "restore") {
    const saved = parsePersistedLayout(JSON.parse(localStorage.getItem(SPLIT_LAYOUT_KEY)!));
    expect(saved).not.toBeNull();
    useSplitStore.setState(saved!);
    useChatStore.setState({
      openTabs: readPersistedTabs().map(restoreCodexPermission), active: readPersistedActive(),
    });
  }
  const [left, right] = listPanes(split().root);
  expect(get().active).toMatchObject(c);
  expect(right.session).toMatchObject(c);
  get().setDraft(rightKey, "右侧草稿");
  expect.soft(left.session).toMatchObject({ ...a, permission: "manual" });
  expect.soft(paneIdForSession(a)).toBe(left.id);
  expect.soft(paneIdForSession(b)).toBeNull();
  expect(paneIdForSession(c)).toBe(right.id);
  split().focusPane(left.id);
  expect(split().focusedPaneId).toBe(left.id);
  expect.soft(get().active).toMatchObject({ ...a, permission: "manual" });
  expect.soft(get().actionError).toBeNull();
  expect(vi.mocked(ipc.loadSessionPage).mock.calls.some(([, id]) => id === a.sessionId)).toBe(false);
  const target = listPanes(split().root).find(pane => pane.id === split().focusedPaneId)!.session;
  await get().send("检查", ["plan.png"], undefined, target);
  expect(get().drafts[rightKey]).toBe("右侧草稿");
  expect(get().bySession[rightKey]).toMatchObject({ messages: [], streaming: false, queue: [] });
  expect(listPanes(split().root)[1].session).toMatchObject(c);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    ...a, prompt: "检查", imagePaths: ["plan.png"], computerUse: false, permission: "manual", providerId: null,
  }));
});

it("locates and focuses each workspace separately when the two panes share a native ID", () => {
  expect(sessionFromThreadId(sessionKey(engine, a.sessionId, a.workspacePath))).toBeNull();
  openSessionBeside(b, "right");
  const [left, right] = listPanes(split().root);
  expect(paneIdForSession(a)).toBe(left.id);
  expect(paneIdForSession(b)).toBe(right.id);
  expect(get().active).toMatchObject({ ...b, permission: "bypass" });
  split().focusPane(left.id);
  expect(get().active).toMatchObject({ ...a, permission: "manual" });
  split().focusPane(right.id);
  expect(get().active).toMatchObject({ ...b, permission: "bypass" });
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
});

it("refuses to focus a restored tab when the cached transcript belongs to another workspace", () => {
  const shared = sessionKey(engine, a.sessionId, a.workspacePath);
  const historySource = { workspacePath: b.workspacePath, filePath: "/full-access/history.jsonl" };
  useChatStore.setState({
    active: c,
    bySession: { [shared]: { ...EMPTY_SESSION, historySource } },
  });
  get().focusTab(engine, a.sessionId, a.workspacePath);
  expect(get().active).toMatchObject(c);
  expect(get().actionError).toBeTruthy();
  expect(get().bySession[shared].historySource).toEqual(historySource);
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
});
