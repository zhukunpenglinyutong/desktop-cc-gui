import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { deriveEditedFiles } from "./components/agent-task-steps";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type PlanReview, type SessionPage, type SessionMeta } from "@/lib/ipc";
import { COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { useChatStore } from "./store";
import { OPEN_TABS_KEY, persistTabs, readPersistedActive, readPersistedTabs } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";
import { selectActiveMonitorStatuses } from "./active-monitor";
import { listenEngineEvents } from "@/lib/events";
import { handleEngineEvents } from "./store/engine-events";
import { pluginBus, SESSION_ACTIVATED_TOPIC } from "@/features/plugins/runtime/events";
import * as sessionSources from "@/features/plugins/runtime/session-source";

describe("refreshSessions and the not-yet-scanned session", () => {
  beforeEach(() => {
    resetStore();
    useChatStore.setState({ sessions: [], engines: [], workspaces: [] });
    vi.mocked(ipc.listSessions).mockResolvedValue([]);
  });

  const meta = (sessionId: string, title = "新会话"): SessionMeta => ({
    engine: "omp",
    sessionId,
    workspacePath: WS,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title,
    preview: "",
    createdAt: 1,
    updatedAt: 2,
    messageCount: 1,
    pinned: false,
    customTitle: null,
  });

  it.each(["init", "refreshSessions", "refreshEngines"] as const)(
    "keeps the synchronized Codex name when an older %s snapshot arrives last",
    async (action) => {
      const original = { ...meta("thread", "旧名"), engine: "codex" };
      const pending = Promise.withResolvers<SessionMeta[]>();
      vi.mocked(ipc.listSessions)
        .mockReturnValueOnce(pending.promise)
        .mockResolvedValueOnce([{ ...original, title: "新标题😀" }]);
      const older = useChatStore.getState()[action]();
      await useChatStore.getState().refreshSessions();
      pending.resolve([original]);
      await older;
      expect(useChatStore.getState().sessions.map((s) => s.title)).toEqual(["新标题😀"]);
    },
  );

  it.each(["init", "refreshEngines"] as const)(
    "a late %s cannot hide newly enabled Codex sessions",
    async (action) => {
      const codex = { id: "codex", available: true, enabled: true, supportsImages: true, permissions: [] };
      const pending = Promise.withResolvers<SessionMeta[]>();
      vi.mocked(ipc.listSessions)
        .mockReturnValueOnce(pending.promise)
        .mockResolvedValueOnce([{ ...meta("thread", "新标题"), engine: "codex" }]);
      vi.mocked(ipc.listEngines)
        .mockResolvedValueOnce([{ ...codex, enabled: false }])
        .mockResolvedValueOnce([codex]);
      const older = useChatStore.getState()[action]();
      await useChatStore.getState().refreshEngines();
      pending.resolve([]);
      await older;
      expect(useChatStore.getState().engines).toEqual([codex]);
      expect(useChatStore.getState().sessions.map((s) => s.title)).toEqual(["新标题"]);
    },
  );

  it.each(["refreshEngines", "refreshSessions"] as const)(
    "preserves saved tabs when %s finishes before startup workspaces",
    async (action) => {
      const enabled = { id: "omp", available: true, enabled: true, supportsImages: true, permissions: [] };
      const engines = [enabled, { ...enabled, id: "codex", enabled: false }];
      const hidden = { engine: "codex", sessionId: "disabled", workspacePath: WS };
      const active = { engine: "omp", sessionId: "visible", workspacePath: WS };
      const removed = { ...active, sessionId: "removed" };
      const saved = [hidden, active, removed];
      persistTabs(saved, active);
      useChatStore.setState({ engines });
      const workspaces = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listWorkspaces>>>();
      vi.mocked(ipc.listWorkspaces).mockReturnValueOnce(workspaces.promise);
      vi.mocked(ipc.listEngines).mockResolvedValueOnce(engines);
      if (action === "refreshEngines") vi.mocked(ipc.listEngines).mockResolvedValueOnce(engines);
      const current = [meta(active.sessionId), { ...meta(hidden.sessionId), ...hidden }];
      vi.mocked(ipc.listSessions)
        .mockResolvedValueOnce([meta(removed.sessionId)])
        .mockResolvedValueOnce(current);

      const startup = useChatStore.getState().init();
      await useChatStore.getState()[action]();
      expect.soft(readPersistedTabs()).toEqual(saved);
      expect.soft(readPersistedActive()).toEqual(active);
      workspaces.resolve([
        { id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null },
      ]);
      await startup;

      expect(useChatStore.getState().sessions.map((s) => s.sessionId)).toEqual([active.sessionId]);
      expect(useChatStore.getState().openTabs).toEqual([hidden, active]);
      expect(useChatStore.getState().active).toEqual(active);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([current[0]]);
      vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([current[1]]);
      await useChatStore.getState().refreshSessions();
      expect(readPersistedTabs()).toEqual([active]);
      expect(readPersistedActive()).toEqual(active);
    },
  );

  it.each(["refreshSessions", "refreshEngines"] as const)(
    "restores plugin tabs using the newer %s even if the startup source returns last",
    async (action) => {
      const tab = { engine: "codex", sessionId: "remote", workspacePath: WS };
      const fresh = { ...meta(tab.sessionId), ...tab, remote: true, remotePath: "/remote/new" };
      persistTabs([tab], tab);
      vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
        { id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null },
      ]);
      const started = Promise.withResolvers<void>();
      const old = Promise.withResolvers<SessionMeta[]>();
      const sources = vi.spyOn(sessionSources, "listExternalSessionMetas")
        .mockImplementationOnce(() => {
          started.resolve();
          return old.promise;
        })
        .mockResolvedValueOnce([fresh]);
      vi.mocked(ipc.loadRemoteSessionPage).mockClear();
      try {
        const startup = useChatStore.getState().init();
        await started.promise;
        await useChatStore.getState()[action]();
        old.resolve([{ ...fresh, remotePath: "/remote/stale" }]);
        await startup;
        expect(useChatStore.getState().sessions).toEqual([fresh]);
        expect(useChatStore.getState().active).toEqual(tab);
        expect(ipc.loadRemoteSessionPage).toHaveBeenCalledExactlyOnceWith(
          WS, tab.engine, tab.sessionId, fresh.remotePath, 100, undefined,
        );
      } finally {
        sources.mockRestore();
      }
    },
  );

  it.each(["refreshSessions", "refreshEngines"] as const)(
    "keeps a newer startup source when %s waits on its local scan",
    async (action) => {
      const local = { engine: "claude", sessionId: "local", workspacePath: WS };
      const tab = { engine: "codex", sessionId: "remote", workspacePath: WS };
      const fresh = { ...meta(tab.sessionId), ...tab, remote: true, remotePath: "/remote/fresh" };
      persistTabs([local, tab], local);
      const workspaces = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listWorkspaces>>>();
      const scan = Promise.withResolvers<SessionMeta[]>();
      vi.mocked(ipc.listWorkspaces).mockReturnValueOnce(workspaces.promise);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...meta(local.sessionId), ...local }])
        .mockReturnValueOnce(scan.promise);
      const sources = vi.spyOn(sessionSources, "listExternalSessionMetas")
        .mockResolvedValueOnce(action === "refreshSessions" ? [] : [{ ...fresh, remotePath: "/remote/stale" }])
        .mockResolvedValueOnce([fresh]);
      try {
        const startup = useChatStore.getState().init();
        const refresh = useChatStore.getState()[action]();
        workspaces.resolve([
          { id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null },
        ]);
        await startup;
        const updated = { ...meta(local.sessionId, "updated"), ...local };
        scan.resolve([updated]);
        await refresh;
        vi.mocked(ipc.loadRemoteSessionPage).mockClear();
        vi.mocked(ipc.loadSessionPage).mockClear();
        await useChatStore.getState().selectSession(tab.engine, tab.sessionId, WS);
        expect(ipc.loadSessionPage).not.toHaveBeenCalled();
        expect(ipc.loadRemoteSessionPage).toHaveBeenCalledExactlyOnceWith(
          WS, tab.engine, tab.sessionId, fresh.remotePath, 100, undefined,
        );
        expect(useChatStore.getState().sessions).toEqual([updated, fresh]);
      } finally {
        sources.mockRestore();
      }
    },
  );

  it("includes a source registered after an early refresh while workspaces are pending", async () => {
    const tab = { engine: "codex", sessionId: "late-source", workspacePath: WS };
    const fresh = { ...meta(tab.sessionId), ...tab, remote: true, remotePath: "/remote/late" };
    persistTabs([tab], tab);
    const workspaces = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listWorkspaces>>>();
    vi.mocked(ipc.listWorkspaces).mockReturnValueOnce(workspaces.promise);
    const sources = vi.spyOn(sessionSources, "listExternalSessionMetas")
      .mockResolvedValueOnce([]).mockResolvedValueOnce([fresh]);
    try {
      const startup = useChatStore.getState().init();
      await useChatStore.getState().refreshSessions();
      workspaces.resolve([
        { id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null },
      ]);
      await startup;
      expect(useChatStore.getState().sessions).toEqual([fresh]);
      expect(useChatStore.getState().active).toEqual(tab);
    } finally {
      sources.mockRestore();
    }
  });

  it.each(["init", "refreshSessions", "refreshEngines"] as const)(
    "%s retains disabled remote tabs without opening local history",
    async (action) => {
      const first = { engine: "claude", sessionId: "archived", workspacePath: WS };
      const remote = { engine: "codex", sessionId: "remote", workspacePath: WS };
      const enabled = { id: first.engine, available: true, enabled: true, supportsImages: true, permissions: [] };
      const engines = [enabled, { ...enabled, id: remote.engine, enabled: false }];
      const workspaces = [{ id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null }];
      const sources = vi.spyOn(sessionSources, "listExternalSessionMetas");
      try {
        for (const remotePath of [undefined, "/remote/history"]) {
          for (const fallback of [null, { ...first, sessionId: "local" }]) {
            resetStore();
            const tabs = fallback ? [remote, fallback] : [remote];
            persistTabs(tabs, remote);
            useChatStore.setState({ engines, workspaces, sessions: [], activeEngine: first.engine });
            if (action === "init") vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce(workspaces);
            else useChatStore.setState({ openTabs: [first, ...tabs], active: first });
            if (action !== "refreshSessions") vi.mocked(ipc.listEngines).mockResolvedValueOnce(engines);
            vi.mocked(ipc.listSessions).mockResolvedValueOnce(fallback ? [{ ...meta(fallback.sessionId), ...fallback }] : []);
            vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([{ ...meta(first.sessionId), ...first }]);
            sources.mockResolvedValueOnce([{ ...meta(remote.sessionId), ...remote, remote: true, remotePath }]);
            vi.mocked(ipc.loadSessionPage).mockClear();
            vi.mocked(ipc.loadRemoteSessionPage).mockClear();
            await useChatStore.getState()[action]();
            expect(ipc.loadSessionPage).not.toHaveBeenCalledWith(remote.engine, remote.sessionId, 100);
            expect(ipc.loadRemoteSessionPage).not.toHaveBeenCalled();
            expect(useChatStore.getState().openTabs).toEqual(tabs);
            expect(useChatStore.getState().active).toEqual(fallback);
            expect(readPersistedActive()).toEqual(fallback);
            if (fallback) expect(ipc.loadSessionPage).toHaveBeenCalledExactlyOnceWith(first.engine, fallback.sessionId, 100);
            vi.mocked(ipc.loadSessionPage).mockClear();
            if (fallback) useChatStore.getState().closeTab(fallback.engine, fallback.sessionId, WS);
            else useChatStore.getState().focusTab(remote.engine, remote.sessionId, WS);
            expect(ipc.loadSessionPage).not.toHaveBeenCalled();
            if (remotePath) expect(ipc.loadRemoteSessionPage).toHaveBeenCalledExactlyOnceWith(
              WS, remote.engine, remote.sessionId, remotePath, 100, undefined,
            );
            else expect(ipc.loadRemoteSessionPage).not.toHaveBeenCalled();
          }
        }
      } finally {
        sources.mockRestore();
      }
    },
  );

  it.each(["archive", "switch"] as const)(
    "respects a tab %s while startup waits for provider settings",
    async (action) => {
      const first = { engine: "omp", sessionId: "first", workspacePath: WS };
      const second = { ...first, sessionId: "second" };
      persistTabs([first, second], first);
      vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
        { id: "ws", name: "ws", path: WS, lastOpenedAt: null, sortOrder: null, groupId: null },
      ]);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta(first.sessionId), meta(second.sessionId)]);
      const requested = Promise.withResolvers<void>();
      const config = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getCliConfig>>>();
      vi.mocked(ipc.getCliConfig).mockImplementationOnce(() => {
        requested.resolve();
        return config.promise;
      });
      const startup = useChatStore.getState().init();
      await requested.promise;
      if (action === "archive") {
        vi.mocked(ipc.listSessions).mockResolvedValueOnce([meta(second.sessionId)]);
        vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([meta(first.sessionId)]);
        await useChatStore.getState().refreshSessions();
      } else {
        await useChatStore.getState().selectSession(second.engine, second.sessionId, WS);
      }
      config.reject(new Error("offline"));
      await startup;

      const expected = action === "archive" ? [second] : [first, second];
      expect(useChatStore.getState().openTabs).toEqual(expected);
      expect(useChatStore.getState().active).toEqual(second);
      expect(readPersistedTabs()).toEqual(expected);
      expect(readPersistedActive()).toEqual(second);
    },
  );

  it("preserves the current session list on a partial engine refresh", async () => {
    const current = { ...meta("thread", "current"), engine: "codex" };
    useChatStore.setState({ sessions: [current] });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...current, title: "partial" }]);
    vi.mocked(ipc.listArchivedSessions).mockRejectedValueOnce(new Error("unavailable"));
    await useChatStore.getState().refreshEngines();
    expect(useChatStore.getState().sessions).toEqual([current]);
  });

  it.each(["none", "end", "empty", "double", "middle", "new-request"])(
    "merges a Pi reply exactly once when the first history page arrives late (%s)",
    async (mode) => {
      const sessionId = "pi-first-page-" + mode;
      const event = { engine: "pi", sessionId, runId: "run-" + sessionId };
      const page = Promise.withResolvers<SessionPage>();
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const loading = useChatStore.getState().selectSession("pi", sessionId, WS);
      const prompt = { seq: 1, role: "user", text: "hi", ts: null };
      const reply = { seq: 2, role: "assistant", text: "中文🙂", ts: null };
      const marker = {
        seq: 3, role: COMPACT_SUMMARY_ROLE, text: mode === "empty" ? "" : "summary", ts: null,
      };
      const saved = [
        prompt,
        reply,
        ...(mode === "none" ? [] : [marker]),
        ...(mode === "middle" ? [{ seq: 4, role: "tool", text: "Read", ts: null }] : []),
        ...(mode === "double" ? [{ ...marker, seq: 4 }] : []),
        ...(mode === "new-request" ? [{ ...prompt, text: "another question", seq: 4 }] : []),
      ];
      handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: reply.text }], engineDeps());
      if (mode === "middle") {
        handleEngineEvents([{
          ...event, seq: 2, kind: "message", data: { role: "tool", text: "Read", toolCallId: "read-1" },
        }], engineDeps());
      }
      const done = { ...event, seq: 4, kind: "done" as const, data: { usage: null } };
      if (mode === "end") handleEngineEvents([done], engineDeps());
      page.resolve({ messages: saved, nextBefore: null, subagentHistory: [] });
      await loading;
      if (mode === "middle") {
        handleEngineEvents([{
          ...event, seq: 3, kind: "message",
          data: { role: "tool", text: "Read", toolCallId: "read-1", patch: true, result: "ok" },
        }], engineDeps());
      }
      if (mode !== "end") handleEngineEvents([done], engineDeps());
      const rows = useChatStore.getState().bySession["pi/" + sessionId].messages;
      // A second request can legitimately receive identical text.
      const expected = mode === "new-request" ? [...saved, reply] : saved;
      expect(rows.map(m => [m.role, m.text])).toEqual(expected.map(m => [m.role, m.text]));
      expect(rows.map(m => m.seq)).toEqual(expected.map((_, i) => i + 1));
      if (mode === "middle") expect(rows[3]).toMatchObject({ toolCallId: "read-1", result: "ok" });
    },
  );

  it.each([["A"], ["A", "B"], ["AB"]].map(parts => ({ parts })))(
    "reconciles a growing reply after the same tool call with saved $parts", async ({ parts }) => {
      const sessionId = "growing-" + parts.join("-");
      const event = { engine: "codex", sessionId, runId: sessionId };
      const page = Promise.withResolvers<SessionPage>();
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const loading = useChatStore.getState().selectSession(event.engine, sessionId, WS);
      const tool = { role: "tool", text: "Read", toolCallId: "t" };
      handleEngineEvents([
        { ...event, seq: 1, kind: "message", data: tool },
        { ...event, seq: 2, kind: "delta", data: "A" },
        { ...event, seq: 3, kind: "message", data: { ...tool, patch: true, result: "ok" } },
        { ...event, seq: 4, kind: "delta", data: "B" },
      ], engineDeps());
      page.resolve({ messages: [
        { seq: 1, role: "assistant", text: "A", ts: null },
        { seq: 2, role: "user", text: "prompt", ts: null },
        { seq: 3, ...tool, ts: null },
        ...parts.map((text, i) => ({ seq: 4 + i, role: "assistant", text, ts: null })),
      ], nextBefore: null, subagentHistory: [] });
      await loading;
      handleEngineEvents([{ ...event, seq: 5, kind: "done", data: { usage: null } }], engineDeps());
      expect(useChatStore.getState().bySession["codex/" + sessionId].messages).toMatchObject([
        { text: "A" }, { text: "prompt" }, { ...tool, result: "ok" }, { text: "AB", live: false },
      ]);
    },
  );

  it("does not extend a similar reply from another call", async () => {
    const event = { engine: "codex", sessionId: "other-call", runId: "other-call" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    const tool = { role: "tool", text: "Read", toolCallId: "new" };
    handleEngineEvents([
      { ...event, seq: 1, kind: "message", data: tool },
      { ...event, seq: 2, kind: "delta", data: "AB" },
    ], engineDeps());
    page.resolve({ messages: [
      { seq: 1, ...tool, toolCallId: "old", ts: null },
      { seq: 2, role: "assistant", text: "A", ts: null },
    ], nextBefore: null, subagentHistory: [] });
    await loading;
    handleEngineEvents([{ ...event, seq: 3, kind: "done", data: { usage: null } }], engineDeps());
    expect(useChatStore.getState().bySession["codex/other-call"].messages).toMatchObject([
      { toolCallId: "old" }, { text: "A" }, tool, { text: "AB" },
    ]);
  });

  it.each([false, true])("keeps the reply across compaction when patch precedes page=%s", async (early) => {
    const sessionId = "overlap-" + early;
    const event = { engine: "pi", sessionId, runId: sessionId };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, sessionId, WS);
    const tool = { role: "tool", text: "Read", toolCallId: "old" };
    const patch = { ...event, seq: 2, kind: "message" as const, data: { ...tool, patch: true, result: "ok" } };
    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "OK" }], engineDeps());
    if (early) handleEngineEvents([patch], engineDeps());
    page.resolve({ messages: [
      { seq: 1, ...tool, ts: null },
      { seq: 2, role: "assistant", text: "OK", ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "summary", ts: null },
    ], nextBefore: null, subagentHistory: [] });
    await loading;
    if (!early) handleEngineEvents([patch], engineDeps());
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: ", done" },
      { ...event, seq: 4, kind: "done", data: { usage: null } },
    ], engineDeps());
    expect(useChatStore.getState().bySession["pi/" + sessionId].messages).toMatchObject([
      { ...tool, result: "ok" }, { text: "OK" }, { text: "summary" }, { text: "OK, done", live: false },
    ]);
  });

  it.each([false, true])("joins a live reply and question to the first page once (overlap=%s)", async (overlap) => {
    const sessionId = "observed-history";
    const key = "codex/" + sessionId;
    const event = { engine: "codex", sessionId, runId: "observed-history-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("codex", sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "delta", data: "中文🙂" },
      { ...event, seq: 2, kind: "question", data: {
        requestId: "ask-1", input: { questions: [{ question: "Which?", options: [{ label: "A" }] }] },
      } },
    ], engineDeps());
    const rows = () => useChatStore.getState().bySession[key].messages;
    expect(rows().map(m => m.text)).toEqual(["中文🙂", "Which?"]);
    const controlId = rows()[1].seq;
    const history = [{ seq: 10, role: "user", text: "past", ts: null }];
    if (overlap) history.push({ seq: 11, role: "assistant", text: "中文🙂", ts: null });
    page.resolve({ messages: history, nextBefore: 10, subagentHistory: [] });
    await loading;
    expect(rows().map(m => m.text)).toEqual(["past", "中文🙂", "Which?"]);
    expect(rows().map(m => m.seq)).toEqual([10, 11, 12]);
    await useChatStore.getState().respondToQuestion(key, controlId, { "Which?": "A" });
    expect(ipc.answerQuestion).toHaveBeenCalledWith(event.runId, "ask-1", { "Which?": "A" });
    expect(rows()[2].question?.status).toBe("answered");
    runRouting.delete(event.runId);
  });

  it("drains the pending prefix once and keeps the next delta on the same live row", async () => {
    const event = { engine: "codex", sessionId: "pending-prefix", runId: "prefix-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "中文🙂" }], engineDeps());
    page.resolve({ messages: [
      { seq: 7, role: "assistant", text: "中文🙂", ts: null },
      { seq: 8, role: "user", text: "again", ts: null },
      { seq: 9, role: "assistant", text: "中文🙂", ts: null },
    ], nextBefore: 7, subagentHistory: [] });
    await loading;
    handleEngineEvents([
      { ...event, seq: 2, kind: "delta", data: " and more" },
      { ...event, seq: 3, kind: "done", data: { usage: null } },
    ], engineDeps());
    const session = useChatStore.getState().bySession["codex/pending-prefix"];
    expect(session.messages.map(m => m.text)).toEqual(["中文🙂", "again", "中文🙂 and more"]);
    expect(session.messages.at(-1)).toMatchObject({ seq: 9, live: false });
    expect(session.nextBefore).toBe(7);
  });

  it("a late page preserves the partial reply and terminal error", async () => {
    const event = { engine: "codex", sessionId: "partial-error", runId: "partial-error-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "delta", data: "partial" },
      { ...event, seq: 2, kind: "error", data: "session failed" },
    ], engineDeps());
    page.resolve({ messages: [{ seq: 1, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    const session = useChatStore.getState().bySession["codex/partial-error"];
    expect(session.messages.map(m => m.text)).toEqual(["past", "partial"]);
    expect(session).toMatchObject({ streaming: false, loading: false, error: "session failed" });
  });

  it.each(["early", "late", "declined", "output"])("joins exec_command FileChange receipts once (%s)", async (order) => {
    const event = { engine: "codex", sessionId: "exec-patch-" + order, runId: "exec-patch-run-" + order };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    const start = { role: "tool", text: "apply_patch", toolCallId: "codex:file:patch:0", args: { path: "marker.txt" } };
    const receipt = { ...start, patch: true, result: { status: "completed", details: { path: "marker.txt" } } };
    let seq = 0;
    function send(data: typeof start) {
      handleEngineEvents([{ ...event, seq: ++seq, kind: "message", data }], engineDeps());
    }
    if (order === "early") send(start);
    const declined = order === "declined";
    const result = declined ? { status: "declined", isError: true, details: { perFileResults: [] } }
      : order === "output" ? "archived command output" : undefined;
    page.resolve({ messages: [
      { role: "user", text: "edit", ts: null, seq: 1 },
      { role: "tool", text: declined ? "apply_patch" : "exec_command", args: { cmd: "apply_patch <<'PATCH'" },
        toolCallId: "patch", ts: null, seq: 2, result },
    ], nextBefore: null, subagentHistory: [] });
    await loading;
    if (order !== "early") send(start);
    send(receipt);
    send(receipt);
    const rows = useChatStore.getState().bySession["codex/" + event.sessionId].messages;
    expect(rows).toHaveLength(2);
    expect(rows[1]).toMatchObject({ text: "apply_patch", args: { cmd: "apply_patch <<'PATCH'" } });
    expect(deriveEditedFiles(rows, WS)).toEqual(declined ? [] : ["marker.txt"]);
    if (order === "output") expect(rows[1].result).toMatchObject({ output: result });
    runRouting.delete(event.runId);
  });

  it.each(["starts", "receipts", "late", "interleaved"])(
    "reconciles one Codex patch with its per-file updates (%s)", async (order) => {
      const event = { engine: "codex", sessionId: "patch-" + order, runId: "patch-run-" + order };
      const page = Promise.withResolvers<SessionPage>();
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
      const args = "*** Begin Patch\n*** Update File: a.md\n*** Add File: b.md\n*** End Patch";
      const base = { role: "tool", text: "apply_patch" };
      const start = (i: number) => ({ ...base, toolCallId: "codex:file:call:1:" + i, args: { path: i ? "b.md" : "a.md" } });
      const ok = { ...start(0), patch: true, result: { status: "completed", details: { path: "a.md", diff: "+x" } } };
      const rejected = { ...start(1), patch: true, result: { status: "declined", isError: true } };
      let seq = 0;
      const send = (...data: ReturnType<typeof start>[]) => handleEngineEvents(
        data.map(item => ({ ...event, seq: ++seq, kind: "message" as const, data: item })), engineDeps());
      if (order === "starts" || order === "interleaved") send(start(0), start(1));
      if (order === "receipts") send(rejected, ok);
      if (order === "interleaved") send(rejected);
      page.resolve({ messages: [
        { role: "user", text: "edit", ts: null, seq: 4 },
        { ...base, args, toolCallId: "call:1", ts: null, seq: 5 },
      ], nextBefore: null, subagentHistory: [] });
      await loading;
      if (order === "late") send(start(0), start(1));
      if (order !== "receipts") send(rejected, ok, ok);
      const rows = useChatStore.getState().bySession["codex/" + event.sessionId].messages;
      expect(rows).toHaveLength(2);
      expect(rows[1]).toMatchObject({ seq: 5, toolCallId: "call:1", args });
      expect(deriveEditedFiles(rows, WS)).toEqual(["a.md"]);
      expect(JSON.stringify(rows[1].result)).toContain("declined");
      runRouting.delete(event.runId);
    },
  );

  it("keeps the live tool and subsequent patches when the initial snapshot arrives", async () => {
    const event = { engine: "codex", sessionId: "observed-tool", runId: "tool-history-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    const tool = { role: "tool", text: "Read", toolCallId: "call-1" };
    handleEngineEvents([{ ...event, seq: 1, kind: "message", data: tool }], engineDeps());
    page.resolve({ messages: [{ seq: 5, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    handleEngineEvents([{ ...event, seq: 2, kind: "message", data: { ...tool, patch: true, result: "ok" } }], engineDeps());
    const rows = useChatStore.getState().bySession["codex/observed-tool"].messages;
    expect(rows).toHaveLength(2);
    expect(rows[1]).toMatchObject({ seq: 6, ...tool, result: "ok" });
    runRouting.delete(event.runId);
  });

  it("keeps a live answer control bound to its request while history is loading", async () => {
    const key = "claude/history-race";
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("claude", "history-race", WS);
    runRouting.set("history-run", key);
    handleEngineEvents([{
      engine: "claude", sessionId: "history-race", runId: "history-run", seq: 1, kind: "question",
      data: { requestId: "live-q", input: { questions: [{ question: "Which?", options: [{ label: "A" }] }] } },
    }], engineDeps());
    const controlId = useChatStore.getState().bySession[key].messages[0].seq;
    page.resolve({ messages: [{ seq: controlId, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBe("question");
    await useChatStore.getState().respondToQuestion(key, controlId, { "Which?": "A" });
    expect(ipc.answerQuestion).toHaveBeenCalledWith("history-run", "live-q", { "Which?": "A" });
    expect(useChatStore.getState().bySession[key].messages.at(-1)?.question?.status).toBe("answered");
  });

  it.each(["success", "failure"])("ignores a late page %s after archiving", async (outcome) => {
    const item = { ...meta("archived-load"), engine: "claude" };
    const key = "claude/archived-load";
    const page = Promise.withResolvers<SessionPage>();
    useChatStore.setState({ sessions: [item] });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const reading = useChatStore.getState().selectSession(item.engine, item.sessionId, WS);
    await useChatStore.getState().archiveSession(item);
    if (outcome === "success") page.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
    else page.reject(new Error("read failed"));
    await reading;
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBeUndefined();
  });

  it("evicts a large closed history, then reopens it and grants the original directory", async () => {
    const tab = { sessionId: "large-grant", engine: "claude", workspacePath: WS };
    const key = "claude/large-grant";
    useChatStore.setState({ sessions: [{ ...meta(tab.sessionId), ...tab }], active: tab, openTabs: [tab], bySession: {
      [key]: { ...EMPTY_SESSION, messages: [
        { role: "tool", text: "", result: "x".repeat(8_000_000), ts: null, seq: 1 },
        { role: "grant", text: "", path: "/test/grant", grant: { status: "pending" }, ts: null, seq: 2 },
      ] },
    } });
    useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map((m) => m.role)).toEqual(["grant"]);
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBe("permission");
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [{ role: "user", seq: 8, text: "restored", ts: null }], nextBefore: null, subagentHistory: [],
    });
    await useChatStore.getState().selectSession(tab.engine, tab.sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map((m) => m.role)).toEqual(["user", "grant"]);
    await useChatStore.getState().respondToGrant(key, 2, true);
    expect(ipc.grantRoot).toHaveBeenCalledWith("/test/grant");
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBeUndefined();
  });

  it("restores only still-pending plans at startup, before opening any tab", async () => {
    const item = { ...meta("unopened"), engine: "codex" };
    const key = "codex/unopened";
    const pending: PlanReview = {
      planId: "open", revision: 1, engine: item.engine, sessionId: item.sessionId,
      workspacePath: WS, runId: "startup-run", title: "Plan", content: "Plan", contentHash: "hash",
      complete: true, reviewKind: "next_turn", nativePlanId: null, execPermission: "auto",
      status: "awaiting_review", execution: "not_started", decisionIntentAt: null, appliedAt: null,
      createdAt: 1, updatedAt: 1, supersededBy: null,
    };
    const snapshot = Promise.withResolvers<PlanReview[]>();
    vi.mocked(ipc.listPendingPlanReviews).mockReturnValueOnce(snapshot.promise);
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([item]);
    vi.mocked(ipc.listEngines).mockResolvedValueOnce([]);
    vi.mocked(ipc.listPlanReviews).mockClear();
    const init = useChatStore.getState().init();
    const listener = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    listener([{ engine: "codex", sessionId: item.sessionId, runId: "startup-run", seq: 1,
      kind: "plan_review_settled", data: { planId: "already-settled", revision: 1, status: "approved" } }]);
    snapshot.resolve([pending, { ...pending, planId: "already-settled" }, { ...pending, planId: "absent", sessionId: "gone" }]);
    await init;
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().pendingPlanReviewsByKey).toEqual({ [key]: [pending] });
    expect(ipc.listPlanReviews).not.toHaveBeenCalled();
  });

  it.each([true, false])("reconciles a reattributed Windows Antigravity tab before reopening and sending (loaded=%s)", async loaded => {
    const root = "D:\\";
    const project = "D:\\Projects\\demo";
    const tab = { engine: "agy", sessionId: "agy-resume", workspacePath: root };
    const pending = { engine: "agy", sessionId: null, workspacePath: root };
    const original = { ...meta(tab.sessionId), ...tab, filePath: "session.db" };
    const corrected = { ...original, workspacePath: project };
    const messages = [{ role: "user", text: "first", ts: null, seq: 1 }];
    useChatStore.setState({
      active: tab,
      activeEngine: "agy",
      openTabs: [tab, pending],
      drafts: { "agy/agy-resume": "draft" },
      sessions: loaded ? [original] : [],
      bySession: loaded ? { "agy/agy-resume": { ...EMPTY_SESSION, historySource: original, messages } } : {},
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([corrected]);

    await useChatStore.getState().refreshSessions();
    expect(useChatStore.getState().sessions).toEqual([corrected]);
    if (loaded) {
      expect(useChatStore.getState().bySession["agy/agy-resume"].messages).toBe(messages);
      expect(useChatStore.getState().bySession["agy/agy-resume"].historySource?.workspacePath).toBe(project);
    }
    expect(useChatStore.getState().active?.workspacePath).toBe(project);
    expect(useChatStore.getState().drafts["agy/agy-resume"]).toBe("draft");
    // Opening an old search result must also use the indexed project.
    await useChatStore.getState().selectSession("agy", tab.sessionId, root);
    await useChatStore.getState().selectSession("agy", tab.sessionId, project);
    expect(useChatStore.getState().openTabs).toEqual([{ ...tab, workspacePath: project }, pending]);
    await useChatStore.getState().send("continue", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ engine: "agy", sessionId: tab.sessionId, workspacePath: project }),
    );
  });

  it("never moves a Windows Antigravity draft to another session.db", async () => {
    const tab = { engine: "agy", sessionId: "agy-changed", workspacePath: "D:\\" };
    const original = { ...meta(tab.sessionId), ...tab, filePath: "D:\\one\\session.db" };
    const other = { ...original, workspacePath: "D:\\Project", filePath: "D:\\two\\session.db" };
    const key = "agy/agy-changed";
    useChatStore.setState({
      active: tab, openTabs: [tab], sessions: [original], drafts: { [key]: "private" },
      bySession: { [key]: { ...EMPTY_SESSION, historySource: original } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([other]);
    await useChatStore.getState().refreshSessions();
    await useChatStore.getState().selectSession(other.engine, other.sessionId, other.workspacePath);
    expect(useChatStore.getState().active).toEqual(tab);
    expect(useChatStore.getState().bySession[key].historySource).toBe(original);
    expect(useChatStore.getState().drafts[key]).toBe("private");
    expect(await useChatStore.getState().send("private", [])).toBe(false);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("restores a single Windows Antigravity tab after its old workspace is removed", async () => {
    const root = "D:\\";
    const project = "D:\\Projects\\demo";
    const oldTab = { engine: "agy", sessionId: "agy-restored", workspacePath: root };
    const newTab = { ...oldTab, workspacePath: project };
    persistTabs([oldTab, newTab], oldTab);
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta(newTab.sessionId), ...newTab, filePath: "session.db" },
    ]);
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
      { id: "project", name: "demo", path: project, lastOpenedAt: null, sortOrder: null, groupId: null },
    ]);

    await useChatStore.getState().init();

    expect(useChatStore.getState().active).toEqual(newTab);
    expect(useChatStore.getState().openTabs).toEqual([newTab]);
    expect(JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]")).toEqual([newTab]);
  });

  it("keeps the existing POSIX and other-engine tab workspaces", async () => {
    const tabs = [
      { engine: "agy", sessionId: "posix", workspacePath: "/repo" },
      { engine: "omp", sessionId: "other", workspacePath: "D:\\" },
    ];
    useChatStore.setState({ active: tabs[0], openTabs: tabs });
    vi.mocked(ipc.listSessions).mockResolvedValue(tabs.map((tab) => ({
      ...meta(tab.sessionId), ...tab, filePath: "session.db", workspacePath: "D:\\project",
    })));

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().active).toBe(tabs[0]);
    expect(useChatStore.getState().openTabs).toEqual(tabs);
  });

  it("keeps the new chat's row when a refresh lands before the scanner ingests its file", async () => {
    // The reported bug: the engine announces the session id and the sidebar
    // row is upserted optimistically, but adopting the id also files the
    // model (remember_session_model → sessions_changed) and the refresh it
    // triggers replaced the list with a scan that has not seen the new file
    // yet — the row vanished until a manual sync.
    useChatStore.setState({
      sessions: [meta("s-new")],
      bySession: { "omp/s-new": { ...EMPTY_SESSION, streaming: true } },
    });

    await useChatStore.getState().refreshSessions();

    expect(
      useChatStore.getState().sessions.map((s) => s.sessionId),
    ).toContain("s-new");
  });

  it("still drops rows with no local state (external delete cleanup)", async () => {
    useChatStore.setState({ sessions: [meta("s-gone")] });

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("lets the scanned row win once the scanner ingests the file", async () => {
    useChatStore.setState({
      sessions: [meta("s-new")],
      bySession: { "omp/s-new": { ...EMPTY_SESSION, streaming: true } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta("s-new", "VPN 一直超时"), filePath: "s.jsonl" },
    ]);

    await useChatStore.getState().refreshSessions();

    const sessions = useChatStore.getState().sessions;
    expect(sessions).toHaveLength(1);
    expect(sessions[0]).toMatchObject({
      sessionId: "s-new",
      title: "VPN 一直超时",
      filePath: "s.jsonl",
    });
  });

  it("keeps a restored tab and its new draft when an older engine refresh returns an archive", async () => {
    const restored = meta("restored-elsewhere");
    const key = "omp/restored-elsewhere";
    const pending = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listArchivedSessions).mockReturnValueOnce(pending.promise).mockResolvedValueOnce([]);
    vi.mocked(ipc.listSessions).mockResolvedValue([restored]);
    const older = useChatStore.getState().refreshEngines();
    await useChatStore.getState().refreshSessions();
    await useChatStore.getState().selectSession(restored.engine, restored.sessionId, WS);
    useChatStore.getState().setDraft(key, "新草稿");
    const { openTabs, active } = useChatStore.getState();
    pending.resolve([restored]);
    await older;
    const latest = useChatStore.getState();
    expect(latest.archivedSessionKeys[key]).toBeUndefined();
    expect(latest.openTabs).toEqual(openTabs);
    expect(latest.active).toEqual(active);
    expect(latest.drafts[key]).toBe("新草稿");
  });

  it.each(["refreshSessions", "refreshEngines"] as const)(
    "activates and loads the untouched successor once when %s archives the active tab",
    async (action) => {
      const first = { engine: "claude", sessionId: "archived", workspacePath: WS };
      const second = { engine: "codex", sessionId: "successor", workspacePath: WS };
      const next = { ...meta(second.sessionId), ...second, provider: "native", model: "next-model" };
      useChatStore.setState({
        openTabs: [first, second], active: first, activeEngine: first.engine,
        unseen: { "codex/successor": true },
      });
      vi.mocked(ipc.listSessions).mockResolvedValue([next]);
      vi.mocked(ipc.listArchivedSessions).mockResolvedValue([{ ...meta(first.sessionId), ...first }]);
      vi.mocked(ipc.loadSessionPage).mockClear();
      const activated = vi.fn();
      const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, activated);
      try {
        await useChatStore.getState()[action]();
        await useChatStore.getState()[action]();
        expect(useChatStore.getState().active).toEqual(second);
        expect(useChatStore.getState().activeEngine).toBe(second.engine);
        expect(useChatStore.getState().unseen).toEqual({});
        expect(readPersistedTabs()).toEqual([second]);
        expect(readPersistedActive()).toEqual(second);
        expect(ipc.loadSessionPage).toHaveBeenCalledExactlyOnceWith(second.engine, second.sessionId, 100);
        expect(activated).toHaveBeenCalledExactlyOnceWith({
          engine: second.engine, sessionId: second.sessionId, provider: next.provider, model: next.model,
        });
      } finally {
        dispose();
      }
    },
  );

  it.each(["loading", "cached", "draft"])("activates a %s successor without another history read", async (mode) => {
    const first = { engine: "claude", sessionId: "archived", workspacePath: WS };
    const second = { engine: "codex", sessionId: mode === "draft" ? null : "successor", workspacePath: WS };
    useChatStore.setState({
      openTabs: [first, second], active: first, activeEngine: first.engine,
      bySession: mode === "draft" ? {} : {
        "codex/successor": {
          ...EMPTY_SESSION, loading: mode === "loading",
          messages: mode === "cached" ? [{ role: "user", text: "saved", ts: null, seq: 1 }] : [],
        },
      },
    });
    vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([{ ...meta(first.sessionId), ...first }]);
    vi.mocked(ipc.loadSessionPage).mockClear();
    await useChatStore.getState().refreshSessions();
    expect(useChatStore.getState().activeEngine).toBe(second.engine);
    expect(readPersistedActive()).toEqual(second);
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    const retained = vi.fn();
    pluginBus.on(SESSION_ACTIVATED_TOPIC, retained)();
    expect(retained).toHaveBeenCalledExactlyOnceWith({
      engine: second.engine, sessionId: second.sessionId, provider: null, model: null,
    });
  });

  it("respects a synchronous tab switch when publishing an archive", async () => {
    const first = { engine: "claude", sessionId: "archived", workspacePath: WS };
    const second = { engine: "codex", sessionId: "successor", workspacePath: WS };
    const chosen = { ...second, sessionId: "chosen" };
    useChatStore.setState({ openTabs: [first, second, chosen], active: first });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([second, chosen].map(tab => ({ ...meta(tab.sessionId), ...tab })));
    vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([{ ...meta(first.sessionId), ...first }]);
    vi.mocked(ipc.loadSessionPage).mockClear();
    const unsubscribe = useChatStore.subscribe((s, prev) => {
      if (s.archivedSessionKeys["claude/archived"] && !prev.archivedSessionKeys["claude/archived"]) {
        s.focusTab(chosen.engine, chosen.sessionId, WS);
      }
    });
    try {
      await useChatStore.getState().refreshSessions();
      expect(useChatStore.getState().active).toEqual(chosen);
      expect(readPersistedActive()).toEqual(chosen);
      expect(ipc.loadSessionPage).toHaveBeenCalledExactlyOnceWith(chosen.engine, chosen.sessionId, 100);
    } finally {
      unsubscribe();
    }
  });

  it("closes an archived tab when the latest list comes from an engine refresh", async () => {
    const archived = meta("removed-elsewhere");
    const key = "omp/removed-elsewhere";
    const tab = { engine: "omp", sessionId: archived.sessionId, workspacePath: WS };
    useChatStore.setState({
      sessions: [archived], openTabs: [tab], active: tab, drafts: { [key]: "draft" },
      bySession: { [key]: { ...EMPTY_SESSION } },
    });
    const pending = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(pending.promise).mockResolvedValueOnce([]);
    vi.mocked(ipc.listArchivedSessions).mockResolvedValue([archived]);
    const older = useChatStore.getState().refreshSessions();
    await useChatStore.getState().refreshEngines();
    pending.resolve([archived]);
    await older;
    const latest = useChatStore.getState();
    expect(latest.archivedSessionKeys[key]).toBe(true);
    expect(latest.openTabs).toEqual([]);
    expect(latest.active).toBeNull();
    expect(latest.drafts[key]).toBeUndefined();
    expect(latest.bySession[key]).toBeUndefined();
    const activated = vi.fn();
    pluginBus.on(SESSION_ACTIVATED_TOPIC, activated)();
    expect(activated).toHaveBeenCalledExactlyOnceWith({
      engine: null, sessionId: null, provider: null, model: null,
    });
  });

  it("does not preserve an archived live row and closes its open tab", async () => {
    const archived = meta("s-archived");
    const tab = { engine: "omp", sessionId: "s-archived", workspacePath: WS };
    useChatStore.setState({
      sessions: [archived],
      openTabs: [tab],
      active: tab,
      bySession: { "omp/s-archived": { ...EMPTY_SESSION } },
    });
    vi.mocked(ipc.listArchivedSessions).mockResolvedValue([archived]);

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().sessions).toEqual([]);
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().bySession["omp/s-archived"]).toBeUndefined();
  });
});
