import { WS, resetStore, engineDeps } from "@/features/chat/chat-store-test-fixture";
import { beforeEach, expect, it, vi } from "vitest";
import { ipc, type EngineInfo, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import * as sessionSources from "@/features/plugins/runtime/session-source";
import { EMPTY_SESSION, routeRun, runRouting } from "./stream";
import { scheduleIncompleteHistoryReload } from "./engine-lifecycle";
import { handleEngineEvents, settleOrphanedRuns, upsertSessionMetaInto } from "./engine-events";
import { listenComputerUseEscape, listenEngineEvents } from "@/lib/events";
import { composerSourceChanged } from "./session-utils";
import { confirmedBinding, noteFirstBinding } from "./selection-persistence";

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

it.each(["success", "failure"])("keeps C when B's earlier write reports %s last", async result => {
  const active = { ...tab, engine: "omp" };
  const key = "omp/r1";
  let saved = { ...meta, ...active, provider: "A", model: "A-only" };
  set({ active, activeEngine: "omp", openTabs: [active], engines: [], sessions: [saved],
    bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "A" } } });
  const before = Promise.withResolvers<SessionMeta[]>();
  vi.mocked(ipc.listSessions).mockReturnValueOnce(before.promise);
  const oldRead = get().refreshSessions();
  const receipt = Promise.withResolvers<void>();
  const write = (_engine: string, _id: string, provider: string) => {
    saved = { ...saved, provider, model: "" };
    return provider === "B" ? receipt.promise : Promise.resolve();
  };
  vi.mocked(ipc.rememberSessionProvider).mockImplementationOnce(write).mockImplementationOnce(write);
  const first = get().setProvider("omp", "B");
  const b = saved;
  await get().setProvider("omp", "C");
  expect([b.provider, saved.provider]).toEqual(["B", "C"]);
  if (result === "success") receipt.resolve();
  else receipt.reject(new Error("late B failure"));
  await first;
  before.resolve([{ ...b, title: "new title" }]);
  await oldRead;
  expect(get().actionError).toBeNull();
  expect(get().bySession[key]).toMatchObject({ activeProvider: "C", requestedModel: "" });
  expect(get().sessions[0]).toMatchObject({ title: "new title", provider: "C", model: "" });
  const runId = "to-c";
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
  await get().send("to C", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: "C", model: null }));
  handleEngineEvents([{ engine: "omp", runId, sessionId: tab.sessionId, seq: 1, kind: "done", data: {} }], engineDeps());
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...saved, provider: "D", model: "D-only" }]);
  await get().refreshSessions();
  expect(get().bySession[key].activeProvider).toBe("D");
  await get().send("to D", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ providerId: "D", model: "D-only" }));
});

it.each(["A", "B"])("rechecks the saved selector when A is reselected over database owner %s", async owner => {
  const old = { ...meta, provider: "A", model: "old-A", modelStamp: "10" };
  const key = "codex/r1";
  const active = { ...tab, model: old.model };
  set({ active, openTabs: [active], sessions: [old], bySession: {
    [key]: { ...EMPTY_SESSION, activeProvider: "A", requestedModel: old.model },
  } });
  let saved = { ...old, provider: owner, model: owner + "-only", modelStamp: "20" };
  vi.mocked(ipc.rememberSessionProvider).mockImplementationOnce(async (_engine, _sessionId, provider, reset) => {
    if (reset || saved.provider !== provider) saved = { ...saved, provider, model: "", modelStamp: "30" };
  });
  vi.mocked(ipc.listSessions).mockImplementationOnce(async () => [saved]);
  await get().setProvider("codex", "A");
  expect(ipc.rememberSessionProvider).toHaveBeenCalledExactlyOnceWith("codex", "r1", "A", false);
  const model = owner === "A" ? "A-only" : "";
  expect(saved).toMatchObject({ provider: "A", model });
  expect(get().sessions[0]).toEqual(saved);
  expect(get().bySession[key]).toMatchObject({ activeProvider: "A", requestedModel: model });
  await get().send("after reselect", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: "A", model: model || null }));
});

it("uses the channel default if reselecting A cannot verify the saved model", async () => {
  const active = { ...tab, model: "cached" };
  set({ active, openTabs: [active], sessions: [{ ...meta, provider: "A", model: "cached" }],
    bySession: { "codex/r1": { ...EMPTY_SESSION, activeProvider: "A", requestedModel: "cached" } } });
  vi.mocked(ipc.listSessions).mockRejectedValueOnce(new Error("unavailable"));
  await get().setProvider("codex", "A");
  expect(get().sessions[0]).toMatchObject({ provider: "A", model: "", modelStamp: null });
  await get().send("no stale selector", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: "A", model: null }));
});

it.each(["failure", "switch", "close", "archive", "confirmed", "replaced"])(
  "expires the first binding after %s without losing it on an unbound scan", async reason => {
    const key = "codex/r1";
    set({ bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "A" } } });
    noteFirstBinding(key, "A", true);
    noteFirstBinding(key, "A", true);
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta]);
    await get().refreshSessions();
    expect(confirmedBinding(key, "A")).toBe(true);
    expect(confirmedBinding(key, "B")).toBe(false);
    if (reason === "failure") noteFirstBinding(key, "A", false);
    else if (reason === "switch") await get().setProvider("codex", "B");
    else if (reason === "close") get().closeTab(tab.engine, tab.sessionId, WS);
    else {
      if (reason === "archive") vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([meta]);
      else vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta, provider: reason === "confirmed" ? "A" : "B" }]);
      await get().refreshSessions();
    }
    expect(confirmedBinding(key, "A")).toBe(false);
    expect(confirmedBinding(key, "B")).toBe(false);
  },
);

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

const shared = "codex/r1";
const remote = { ...meta, remote: true, remotePath: "/remote/chat" };
const other = { ...meta, workspacePath: "/other", filePath: "/local/chat" };
const remotePage = {
  messages: [{ role: "user", seq: 1, ts: null, text: "remote" }], nextBefore: null, subagentHistory: [],
};

it.each(["claude", "codex"])("binds a new %s session to its first remote transcript exactly once", async engine => {
  const pending = { ...tab, engine, sessionId: null };
  const row = { ...remote, engine };
  const key = engine + "/r1";
  set({ active: pending, activeEngine: engine, openTabs: [pending], engines: [] });
  const source = vi.spyOn(sessionSources, "listExternalSessionMetas");
  try {
    const event = { runId: "new-" + engine, engine, sessionId: row.sessionId };
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: event.runId, sessionId: null });
    await get().send("first", []);
    get().queueMessage("second", ["attachment.png"]);
    handleEngineEvents([
      { ...event, seq: 1, kind: "session", data: row.sessionId },
      { ...event, seq: 2, kind: "done", data: {} },
    ], { ...engineDeps(), upsertSessionMeta: candidate => upsertSessionMetaInto(set, candidate) });
    get().setDraft(key, "draft");
    const old = get().bySession[key];
    source.mockResolvedValueOnce([row]);
    await get().refreshSessions();
    expect(composerSourceChanged(get(), get().active!)).toBe(false);
    expect(get().bySession[key].messages).toBe(old.messages);
    expect(await get().sendQueuedNow(old.queue[0].id, key)).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(get().bySession[key].queue).toEqual([]);
    source.mockResolvedValueOnce([{ ...row, remotePath: "/different" }]);
    await get().refreshSessions();
    expect(composerSourceChanged(get(), get().active!)).toBe(true);
    expect(get().drafts[key]).toBe("draft");
    expect(get().bySession[key].historySource?.remotePath).toBe(row.remotePath);
  } finally {
    source.mockRestore();
  }
});

it("binds the first scan even when it beats the launch acknowledgement", async () => {
  const pending = { ...tab, sessionId: null };
  set({ active: pending, openTabs: [pending] });
  const launch = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
  const sending = get().send("first", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
  const source = vi.spyOn(sessionSources, "listExternalSessionMetas").mockResolvedValueOnce([remote]);
  try {
    await get().refreshSessions();
    launch.resolve({ runId: "race", sessionId: tab.sessionId });
    await sending;
    expect(get().bySession[shared].historySource?.remotePath).toBe(remote.remotePath);
    expect(composerSourceChanged(get(), tab)).toBe(false);
  } finally {
    source.mockRestore();
  }
});

it.each(["other workspace", "new registration", "conflicting paths", "existing local"])(
  "keeps the queue and draft on an unverified first remote route (%s)", async mode => {
    const prior = mode === "existing local" ? { workspacePath: WS } : { workspacePath: WS, pendingWorkspaceId: "ws" };
    set({ bySession: { [shared]: { ...EMPTY_SESSION, historySource: prior } } });
    if (mode === "new registration") set({ workspaces: [{ ...get().workspaces[0], id: "replaced" }] });
    get().setDraft(shared, "private draft");
    get().queueMessage("private queue", []);
    const queue = get().bySession[shared].queue;
    const source = vi.spyOn(sessionSources, "listExternalSessionMetas");
    try {
      source.mockResolvedValueOnce([mode === "conflicting paths"
        ? { ...remote, remotePath: undefined, remotePathConflict: true } : remote]);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce(mode === "other workspace" ? [other] : []);
      await get().refreshSessions();
      expect(composerSourceChanged(get(), tab)).toBe(true);
      expect(await get().sendQueuedNow(queue[0].id, shared)).toBe(false);
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(get().drafts[shared]).toBe("private draft");
      expect(get().bySession[shared].queue).toBe(queue);
      expect(get().bySession[shared].historySource).toBe(prior);
    } finally {
      source.mockRestore();
    }
  },
);

it("follows only the local Codex rollout's compression changes, keeping the same messages and draft", async () => {
  const filePath = "/history/rollout-r1.jsonl";
  const plain = { ...meta, filePath };
  const packed = { ...meta, filePath: filePath + ".zst" };
  set({ sessions: [packed] });
  await get().selectSession(tab.engine, tab.sessionId, WS);
  await get().send("resume", []);
  handleEngineEvents([{ ...tab, runId: "run-1", seq: 1, kind: "done", data: {} }], engineDeps());
  get().setDraft(shared, "next");
  const messages = get().bySession[shared].messages;
  for (const row of [plain, packed, plain]) {
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([row]);
    await get().refreshSessions();
    expect(get().bySession[shared].historySource?.filePath).toBe(row.filePath);
    expect(get().bySession[shared].messages).toBe(messages);
    expect(composerSourceChanged(get(), tab)).toBe(false);
  }
  await get().send("next", []);
  expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...packed, filePath: "/other/rollout-r1.jsonl.zst" }]);
  await get().refreshSessions();
  expect(composerSourceChanged(get(), tab)).toBe(true);
  expect(get().bySession[shared].historySource?.filePath).toBe(filePath);
});

it("pins the first local scan of a placeholder and refuses later path rewrites", async () => {
  set({ sessions: [meta], bySession: { [shared]: { ...EMPTY_SESSION, historySource: meta } } });
  const original = { ...meta, filePath: "/first.jsonl" };
  vi.mocked(ipc.listSessions).mockResolvedValueOnce([original])
    .mockResolvedValueOnce([{ ...meta, filePath: "/other.jsonl" }]);
  await get().refreshSessions();
  expect(composerSourceChanged(get(), tab)).toBe(false);
  await get().refreshSessions();
  expect(composerSourceChanged(get(), tab)).toBe(true);
  expect(get().bySession[shared].historySource?.filePath).toBe(original.filePath);
});

it("claims a first remote refresh before activating it and keeps the forced response", async () => {
  set({ active: null, openTabs: [], sessions: [remote] });
  vi.mocked(ipc.loadRemoteSessionPage).mockResolvedValueOnce(remotePage);
  await get().reloadSession(remote, {
    onAccepted: () => void get().selectSession(tab.engine, tab.sessionId, WS),
  });
  expect(get().active).toEqual(tab);
  expect(ipc.loadRemoteSessionPage).toHaveBeenCalledExactlyOnceWith(
    WS, "codex", "r1", remote.remotePath, 100, null, true,
  );
  expect(get().bySession[shared].messages).toEqual(remotePage.messages);
});

it("recovers incomplete history using its original source rather than the first same-ID row", async () => {
  set({ sessions: [other, remote], bySession: {
    [shared]: { ...EMPTY_SESSION, historySource: remote, recoverEarlyHistory: true, historyEvicted: true },
  } });
  vi.mocked(ipc.loadRemoteSessionPage).mockResolvedValueOnce(remotePage);
  scheduleIncompleteHistoryReload(shared, engineDeps());
  await vi.waitFor(() => expect(get().bySession[shared].recoverEarlyHistory).toBeUndefined());
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
  expect(get().bySession[shared].historySource).toMatchObject(remote);
  expect(get().bySession[shared].messages).toEqual(remotePage.messages);
});

it("does not adopt an unowned event for an ambiguous session ID", () => {
  const cached = { ...EMPTY_SESSION, historySource: remote };
  set({ sessions: [other, remote], bySession: { [shared]: cached } });
  const event = { engine: tab.engine, sessionId: tab.sessionId, runId: "ambiguous-run" };
  handleEngineEvents([
    { ...event, seq: 1, kind: "message", data: { role: "assistant", text: "unowned" } },
    { ...event, seq: 2, kind: "done", data: {} },
  ], engineDeps());
  expect(get().bySession[shared]).toBe(cached);
  expect(runRouting.has(event.runId)).toBe(false);
});

it("leaves no closed tab selected if a busy neighbor cannot be activated", () => {
  const active = { ...tab, sessionId: "other" };
  set({
    openTabs: [tab, active], active, sessions: [{ ...remote, remotePath: "/changed" }],
    bySession: { [shared]: { ...EMPTY_SESSION, historySource: remote, streaming: true } },
  });
  get().closeTab(active.engine, active.sessionId, active.workspacePath);
  expect(get().openTabs).toEqual([tab]);
  expect(get().active).toBeNull();
  expect(get().actionError).toBeTruthy();
});

it.each(["single", "reordered"])("keeps a %s queue intact if the source changed before sending", async mode => {
  set({ sessions: [remote], bySession: { [shared]: { ...EMPTY_SESSION, historySource: remote } } });
  if (mode === "reordered") get().queueMessage("first", []);
  get().queueMessage("send me", ["photo.png"]);
  const queue = get().bySession[shared].queue;
  set({ sessions: [{ ...remote, remotePath: "/changed" }] });
  expect(await get().sendQueuedNow(queue.at(-1)!.id, shared)).toBe(false);
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(get().bySession[shared].queue).toEqual(queue);
});

it("does not recover an incomplete turn from a different workspace even if only that row remains", async () => {
  const cached = { ...EMPTY_SESSION, historySource: meta, recoverEarlyHistory: true, historyEvicted: true };
  set({ sessions: [other], bySession: { [shared]: cached } });
  scheduleIncompleteHistoryReload(shared, engineDeps());
  await Promise.resolve();
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
  expect(get().bySession[shared]).toBe(cached);
});

it.each(["refresh", "select"])("drops a late remote %s if the catalog retargets the path during the read", async mode => {
  const pending = Promise.withResolvers<typeof remotePage>();
  vi.mocked(ipc.loadRemoteSessionPage).mockReturnValueOnce(pending.promise);
  set({ sessions: [remote], bySession: { [shared]: { ...EMPTY_SESSION, historySource: remote } } });
  const read = mode === "refresh" ? get().reloadSession(remote)
    : get().selectSession(remote.engine, remote.sessionId, remote.workspacePath);
  set({ sessions: [{ ...remote, remotePath: "/changed" }] });
  pending.resolve(remotePage);
  await read;
  expect(get().bySession[shared].loading).toBe(false);
  expect(get().bySession[shared].messages).toEqual([]);
  expect(get().actionError).toBeTruthy();
});

it.each(["draft", "image"])("retains ownership of an unsent %s after evicting the closed transcript", async kind => {
  const large = { role: "assistant", text: "x".repeat(8_000_000), seq: 1, ts: null };
  set({
    sessions: [remote, other], composerAttachments: {}, drafts: {}, actionError: null,
    bySession: { [shared]: { ...EMPTY_SESSION, historySource: remote, messages: [large] } },
  });
  if (kind === "draft") get().setDraft(shared, "private");
  else get().setComposerAttachments(shared, { images: ["private.png"], error: null, previews: {} });
  get().closeTab(tab.engine, tab.sessionId, WS);
  expect(get().bySession[shared]).toMatchObject({ historyEvicted: true, messages: [], historySource: remote });
  await get().selectSession(other.engine, other.sessionId, other.workspacePath);
  expect(get().active).toBeNull();
  expect(get().actionError).toBeTruthy();
  expect(ipc.loadSessionPage).not.toHaveBeenCalled();
  await get().selectSession(tab.engine, tab.sessionId, WS);
  expect(get().active).toEqual(tab);
  if (kind === "draft") expect(get().drafts[shared]).toBe("private");
  else expect(get().composerAttachments[shared].images).toEqual(["private.png"]);
  set({ composerAttachments: {} });
});

it.each(["manual", "automatic"])("preserves queued items and order when the source changes during %s drain", async mode => {
  await get().init();
  const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
  const runId = "queue-" + mode;
  routeRun(runId, shared);
  set({
    active: tab, openTabs: [tab], sessions: [remote], actionError: null,
    bySession: { [shared]: { ...EMPTY_SESSION, streaming: true, historySource: remote } },
    streamingByKey: { [shared]: true },
  });
  get().queueMessage("first", []);
  get().queueMessage("second", ["photo.png"]);
  const queue = get().bySession[shared].queue;
  const stop = Promise.withResolvers<boolean>();
  if (mode === "manual") vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
  const sending = mode === "manual" ? get().sendQueuedNow(queue[1].id, shared) : undefined;
  set({ sessions: [{ ...remote, remotePath: "/changed" }] });
  emit([{ runId, engine: tab.engine, sessionId: tab.sessionId, seq: 1, kind: "done", data: { usage: null } }]);
  stop.resolve(true);
  if (sending) expect(await sending).toBe(false);
  expect(get().bySession[shared].interrupted).toBe(mode === "manual");
  expect(get().bySession[shared].queue).toEqual(queue);
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  expect(get().actionError).toBeTruthy();
});
