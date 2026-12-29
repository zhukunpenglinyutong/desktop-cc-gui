import { WS, resetStore } from "@/features/chat/chat-store-test-fixture";
import { beforeEach, expect, it, vi } from "vitest";
import { ipc, type EngineInfo, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import * as sessionSources from "@/features/plugins/runtime/session-source";
import { EMPTY_SESSION, routeRun, runRouting } from "./stream";
import { settleOrphanedRuns } from "./engine-events";
import { listenComputerUseEscape, listenEngineEvents } from "@/lib/events";

vi.mock("@/lib/platform", async (original) => ({
  ...(await original<typeof import("@/lib/platform")>()),
  isWeb: false,
}));

const { setState: set, getState: get } = useChatStore;
const tab = { engine: "codex", sessionId: "r1", workspacePath: WS };
const meta: SessionMeta = {
  ...tab, filePath: "", fileSize: 0, fileMtimeMs: 0, createdAt: 1, updatedAt: 1,
  messageCount: 1, title: "", preview: "", pinned: false, customTitle: null,
};
const engine: EngineInfo = {
  id: "codex", enabled: true, available: true, supportsImages: true, permissions: [],
};

beforeEach(() => {
  vi.clearAllMocks();
  resetStore();
  set({
    engines: [engine], openTabs: [tab], active: tab, sessions: [], hiddenRemoteSessions: [],
    workspaces: [{ id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null }],
  });
});

it("sends to the newly saved provider even if an older engine scan resolves first", async () => {
  const slow = Promise.withResolvers<EngineInfo[]>();
  const key = "codex/r1";
  const old = { ...meta, provider: "a" };
  set({
    sessions: [old],
    bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "a" } },
  });
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([old]);
  vi.mocked(ipc.listEngines).mockReturnValueOnce(slow.promise);
  const scan = get().refreshEngines();

  const write = Promise.withResolvers<void>();
  vi.mocked(ipc.rememberSessionProvider).mockReturnValueOnce(write.promise);
  const switched = get().setProvider("codex", "b");
  // The native sessions_changed event starts a second read before the write returns.
  const reload = Promise.withResolvers<SessionMeta[]>();
  vi.mocked(ipc.listSessions).mockReturnValueOnce(reload.promise);
  const rescan = get().refreshSessions();
  write.resolve();
  await switched;
  expect(get().bySession[key].activeProvider).toBe("b");

  slow.resolve([engine]);
  await scan;
  expect(get().sessions[0].provider).toBe("b");
  await get().send("message", []);
  reload.resolve([{ ...meta, provider: "b" }]);
  await rescan;
  expect.soft(vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0].providerId).toBe("b");
  expect(vi.mocked(ipc.rememberSessionProvider).mock.calls.at(-1)?.[2]).toBe("b");
});

it("never loads local history if a disabled remote tab's plugin misses one scan", async () => {
  const source = vi.spyOn(sessionSources, "listExternalSessionMetas");
  try {
    set({ engines: [{ ...engine, enabled: false }], active: null });
    source.mockResolvedValueOnce([{ ...meta, remote: true, remotePath: "/remote/file" }])
      .mockResolvedValueOnce([]);
    await get().refreshSessions();
    expect(get().openTabs).toHaveLength(1);
    await get().refreshSessions();
    get().focusTab(tab.engine, tab.sessionId, tab.workspacePath);
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.loadRemoteSessionPage).toHaveBeenCalledWith(
      WS, tab.engine, tab.sessionId, "/remote/file", 100, undefined,
    );
  } finally {
    source.mockRestore();
  }
});

it("binds hidden remote history before fetching and rejects stale pagination after a path change", async () => {
  const route = { ...meta, remote: true, remotePath: "/A" };
  set({ hiddenRemoteSessions: [route] });
  vi.mocked(ipc.loadRemoteSessionPage).mockResolvedValueOnce({
    messages: [{ role: "user", seq: 4, text: "A", ts: null }], nextBefore: 4, subagentHistory: [],
  });
  await get().selectSession(tab.engine, tab.sessionId, WS);
  expect(get().bySession["codex/r1"].historySource).toMatchObject(route);
  set({ sessions: [{ ...route, remotePath: "/B" }], hiddenRemoteSessions: [] });
  await get().loadEarlier();
  expect(ipc.loadRemoteSessionPage).toHaveBeenCalledTimes(1);
  expect(get().actionError).toBeTruthy();
  await get().selectSession(tab.engine, tab.sessionId, WS);
  expect(ipc.loadRemoteSessionPage).toHaveBeenLastCalledWith(WS, "codex", "r1", "/B", 100, undefined);
  expect(get().bySession["codex/r1"].messages).toEqual([]);
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
});

async function setupComputerUse() {
  await get().init();
  const esc = vi.mocked(listenComputerUseEscape).mock.calls.at(-1)![0];
  const omp = { ...engine, id: "omp", supportsComputerUse: true };
  const active = { ...tab, engine: "omp" };
  const item = { ...meta, ...active };
  set({ engines: [omp], activeEngine: "omp", active, openTabs: [active], sessions: [item] });

  return { esc, active, item };
}

it.each(["press", "finish", "orphan"])("keeps Esc operational when refreshEngines observes an archive - %s", async (mode) => {
  const { esc, item } = await setupComputerUse();
  const slow = Promise.withResolvers<EngineInfo[]>();
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([]);
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([item]);
  vi.mocked(ipc.listEngines).mockReturnValueOnce(slow.promise);
  const scan = get().refreshEngines();

  await get().send("fake task", [], { computerUse: true });
  expect(ipc.computerUseSetActive).toHaveBeenCalledWith(true);
  expect(runRouting.get("run-1")).toBe("omp/r1");
  slow.resolve(get().engines);
  await scan;
  expect(runRouting.get("run-1")).toBe("omp/r1");

  expect(get().bySession["omp/r1"]).toBeUndefined();
  if (mode === "orphan") {
    settleOrphanedRuns(set, [["run-1", "omp/r1"]]);
    expect(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false);
    return;
  }
  if (mode === "finish") {
    const receive = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    receive([{ runId: "run-1", engine: "omp", sessionId: "r1", seq: 1, kind: "done", data: { usage: null } }]);
    expect(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false);
    return;
  }

  esc();
  await Promise.resolve();
  expect(ipc.interruptSession).toHaveBeenCalledWith("run-1");
});

it("retains the actual id if an archive arrives before a legacy send acknowledgement", async () => {
  const { esc, item } = await setupComputerUse();
  const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
  const sending = get().send("pending control", [], { computerUse: true });
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([item]);
  await get().refreshSessions();
  launch.resolve({ runId: "legacy", sessionId: null });
  await sending;
  expect(runRouting.get("legacy")).toBe("omp/r1");
  esc();
  await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false));
  expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith("legacy");
});

it("keeps Esc for a second local run and never interrupts another client's run", async () => {
  const { esc, item, active } = await setupComputerUse();
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "first", sessionId: null })
    .mockResolvedValueOnce({ runId: "second", sessionId: null });
  await get().send("task one", [], { computerUse: true });
  const other = { ...active, sessionId: "other" };
  set({ active: other, openTabs: [active, other] });
  await get().send("task two", [], { computerUse: true });
  vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([item, { ...item, ...other }]);
  await get().refreshSessions();
  routeRun("observer", "omp/other");
  const receive = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
  receive([{ runId: "first", engine: "omp", sessionId: "r1", seq: 1, kind: "error", data: "failed" }]);
  expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
  esc();
  await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenLastCalledWith(false));
  expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith("second");
  expect([...runRouting.keys()]).toEqual(["observer"]);
});

it("accepts later provider changes from another client after ignoring stale reads and write ACKs", async () => {
  const key = "codex/r1";
  const slow = Promise.withResolvers<SessionMeta[]>();
  vi.mocked(ipc.listSessions).mockReturnValueOnce(slow.promise);
  const scan = get().refreshSessions();
  const first = Promise.withResolvers<void>();
  vi.mocked(ipc.rememberSessionProvider).mockReturnValueOnce(first.promise);
  const pending = get().setProvider("codex", "a");
  await get().setProvider("codex", "b");
  first.resolve();
  await pending;
  slow.resolve([{ ...meta, provider: "old" }]);
  await scan;
  expect(get().bySession[key].activeProvider).toBe("b");

  vi.mocked(ipc.rememberSessionProvider).mockRejectedValueOnce("conflict");
  await get().setProvider("codex", "rejected");
  expect(get().bySession[key].activeProvider).toBe("b");
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta, provider: "external" }]);
  await get().refreshSessions();
  expect(get().bySession[key].activeProvider).toBe("external");
});

it("keeps only open, unreplaced remote routes and matches their workspace", async () => {
  const source = vi.spyOn(sessionSources, "listExternalSessionMetas");
  const remote = { ...meta, remote: true, remotePath: "/remote/old" };
  const fresh = { ...remote, remotePath: "/remote/new" };
  try {
    set({ engines: [{ ...engine, enabled: false }], active: null, hiddenRemoteSessions: [remote] });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta, workspacePath: "/other" }]);
    source.mockResolvedValueOnce([]).mockResolvedValueOnce([fresh]).mockResolvedValueOnce([]);
    await get().refreshSessions();
    expect(get().hiddenRemoteSessions).toEqual([remote]);
    await get().refreshSessions();
    expect(get().hiddenRemoteSessions).toEqual([fresh]);
    get().closeTab(tab.engine, tab.sessionId, WS);
    await get().refreshSessions();
    expect(get().hiddenRemoteSessions).toEqual([]);
  } finally {
    source.mockRestore();
  }
});
