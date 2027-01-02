import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";
import { handleEngineEvents } from "./store/engine-events";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";

describe("compactContext and refreshSessionUsage", () => {
  beforeEach(resetStore);

  it("retries a successful but unchanged history read until the final usage is persisted", async () => {
    const key = "codex/delayed-write";
    const previous = { input_tokens: 1000, model_context_window: 200000 };
    const latest = { input_tokens: 90000, model_context_window: 1000000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: previous } } });
    vi.mocked(ipc.loadSessionPage)
      .mockResolvedValueOnce({ messages: [{ usage: previous }] } as any)
      .mockResolvedValueOnce({ messages: [{ usage: latest }] } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    expect(useChatStore.getState().bySession[key].usage).toEqual(latest);
  });

  it.each(["CCGUI_CODEX_HISTORY_RECOVERY_FAILED", Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED")])(
    "keeps draft, attachments and queue when Codex history recovery fails (%s)", async error => {
      const tab = { engine: "codex", sessionId: "torn", workspacePath: WS };
      const key = "codex/torn";
      useChatStore.setState({ active: tab, openTabs: [tab], composerAttachments: {},
        bySession: { [key]: { ...EMPTY_SESSION } } });
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        useChatStore.getState().queueMessage("later", [], undefined, tab);
        throw error;
      });
      await useChatStore.getState().send("recover me", ["paste.png"]);
      const state = useChatStore.getState();
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(state.bySession[key].queue.map(item => item.text)).toEqual(["later"]);
      expect(state.bySession[key].streaming).toBe(false);
      expect(state.bySession[key].messages).toHaveLength(0);
      expect(state.drafts[key]).toBe("recover me");
      expect(state.composerAttachments[key].images).toEqual(["paste.png"]);
      expect(state.bySession[key].error).toContain("Codex");
      expect(state.bySession[key].error).not.toContain("CCGUI_");
    },
  );

  it("refreshes an existing session before sending without waiting for history", async () => {
    const tab = { engine: "codex", sessionId: "before-send", workspacePath: WS };
    const key = "codex/before-send";
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const history = Promise.withResolvers<any>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(history.promise);
    await useChatStore.getState().send("hello", []);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("codex", "before-send", 100);
    expect(ipc.sendMessage).toHaveBeenCalled();
    history.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
  });

  it.each([true, false])("restores an unsent prompt without draining the queue (resume first: %s)", async (resumeFirst) => {
    const tab = { engine: "claude", sessionId: "race", workspacePath: WS };
    const key = "claude/race";
    const event = { runId: "parked", sessionId: "race", engine: "claude" };
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked"] } },
    });
    const drainQueue = vi.fn();
    const deps = { ...engineDeps(), drainQueue };
    const resume = () => handleEngineEvents([{ ...event, seq: 2, kind: "turn_resumed", data: null }], deps);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      useChatStore.getState().setDraft(key, "new draft");
      useChatStore.getState().setComposerAttachments(key, { images: ["new.png"], previews: {}, error: null });
      useChatStore.getState().queueMessage("queued", [], undefined, tab);
      if (resumeFirst) resume();
      throw new Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await useChatStore.getState().send("hello", ["old.png"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(useChatStore.getState().bySession[key].queue).toHaveLength(1);
    expect(drainQueue).not.toHaveBeenCalled();
    if (!resumeFirst) resume();
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "background" },
      { ...event, seq: 4, kind: "done", data: {} },
    ], deps);
    const state = useChatStore.getState();
    expect(state.bySession[key].messages.some(m => m.text === "hello")).toBe(false);
    expect(state.drafts[key]).toBe("hello\nnew draft");
    expect(state.composerAttachments[key].images).toEqual(["old.png", "new.png"]);
    expect(state.bySession[key].streaming).toBe(false);
    expect(drainQueue).toHaveBeenCalledExactlyOnceWith(key);
  });

  it("finishes a Claude insertion before its late IPC acknowledgement exactly once", async () => {
    const tab = { engine: "claude", sessionId: "early", workspacePath: WS };
    const key = "claude/early";
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["old"] } } });
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.claude-early", {
      afterTurn: e => { finished.push(e.turnId); },
    });
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        const done = { engine: "claude", runId: runId!, sessionId: "early", kind: "done" as const, data: {}, seq: 1 };
        handleEngineEvents([{ ...done, runId: "old" }, done, done], engineDeps());
        return { runId: runId!, sessionId: "early" };
      });
      await useChatStore.getState().send("hello", []);
      await vi.waitFor(() => expect(finished).toEqual([vi.mocked(ipc.sendMessage).mock.calls[0][0].runId]));
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(useChatStore.getState().bySession[key].error).toBeFalsy();
    } finally {
      dispose();
    }
  });

  it("refreshes again when a send fails before any engine event", async () => {
    const tab = { engine: "codex", sessionId: "failed-send", workspacePath: WS };
    const key = "codex/failed-send";
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    vi.mocked(ipc.loadSessionPage).mockClear();
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("spawn failed"));
    await useChatStore.getState().send("hello", []);
    expect(ipc.loadSessionPage).toHaveBeenCalledTimes(2);
    expect(useChatStore.getState().bySession[key].streaming).toBe(false);
  });

  it("refreshing a closed background session reads its own id, not the active tab", async () => {
    const active = { engine: "claude", sessionId: "foreground", workspacePath: WS };
    const key = "codex/background";
    useChatStore.setState({ active, openTabs: [active], bySession: { [key]: { ...EMPTY_SESSION } } });
    await useChatStore.getState().refreshSessionUsage(key);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("codex", "background", 100);
  });

  it("a slow refresh cannot overwrite newer live usage or lose a 1M window", async () => {
    const key = "codex/refresh-race";
    const oldUsage = { input_tokens: 1000, model_context_window: 1_000_000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: oldUsage } } });
    const history = Promise.withResolvers<any>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(history.promise);
    const refreshing = useChatStore.getState().refreshSessionUsage(key);
    const latestUsage = { input_tokens: 90000, model_context_window: 1_000_000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: latestUsage } } });
    history.resolve({ messages: [{ usage: { input_tokens: 2000 } }] });
    await refreshing;
    expect(useChatStore.getState().bySession[key].usage).toBe(latestUsage);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [{ usage: { input_tokens: 91000 } }] } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    expect(useChatStore.getState().bySession[key].usage).toEqual({ input_tokens: 91000, model_context_window: 1_000_000 });
  });

  it("a claude turn-sum settles down to the smaller occupancy the file holds", async () => {
    const key = "claude/turn-sum";
    // What a claude result line carries: every request of the turn added up
    // (billing), which is far past the window the meter measures against. The
    // transcript keeps the last request's prompt — the real occupancy.
    const turnSum = {
      input_tokens: 51_755,
      output_tokens: 5_713,
      cache_read_input_tokens: 4_900_000,
      model_context_window: 1_000_000,
    };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: turnSum } } });
    const occupancy = {
      input_tokens: 600,
      output_tokens: 927,
      cache_read_input_tokens: 162_176,
    };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [{ seq: 1, role: "assistant", text: "hi", ts: "2026-09-18T00:00:00Z", usage: occupancy }],
    } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    // The decrease must land — a re-read is newer than a turn sum, not staler —
    // while the window only the live report knew survives the swap.
    expect(useChatStore.getState().bySession[key]?.usage).toEqual({
      ...occupancy,
      model_context_window: 1_000_000,
    });
  });

  it("refreshSessionUsage updates session usage from session history", async () => {
    const tab = { engine: "claude", sessionId: "sess-compact", workspacePath: WS };
    const key = "claude/sess-compact";
    useChatStore.setState({
      activeEngine: "claude",
      openTabs: [tab],
      active: tab,
      bySession: {
        [key]: { ...EMPTY_SESSION },
      },
    });

    const mockUsage = { inputTokens: 1200, outputTokens: 300, totalTokens: 1500 };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        {
          seq: 1,
          role: "assistant",
          text: "hello",
          ts: "2026-09-10T12:00:00Z",
          usage: mockUsage,
        },
      ] as any,
      nextBefore: null,
      subagentHistory: [],
    });

    await useChatStore.getState().refreshSessionUsage(key);

    expect(ipc.loadSessionPage).toHaveBeenCalledWith("claude", "sess-compact", 100);
    expect(useChatStore.getState().bySession[key]?.usage).toEqual(mockUsage);
  });

  it("loadHistoryPage routes remote metas through loadRemoteSessionPage", async () => {
    useChatStore.setState({
      sessions: [
        {
          engine: "codex",
          sessionId: "remote-1",
          workspacePath: WS,
          filePath: "",
          fileSize: 0,
          fileMtimeMs: 0,
          title: "remote",
          preview: "",
          createdAt: null,
          updatedAt: null,
          messageCount: 0,
          pinned: false,
          customTitle: null,
          remote: true,
          remotePath: "/home/u/x.jsonl",
        } as any,
      ],
    });
    await useChatStore.getState().selectSession("codex", "remote-1", WS);
    expect(ipc.loadRemoteSessionPage).toHaveBeenCalledWith(WS, "codex", "remote-1", "/home/u/x.jsonl", 100, undefined);
    expect(ipc.loadSessionPage).not.toHaveBeenCalledWith("codex", "remote-1", 100);
  });

  it("deleteSession routes remote metas through deleteRemoteSession", async () => {
    const remoteMeta: SessionMeta = {
      engine: "dsh",
      sessionId: "remote-1",
      workspacePath: WS,
      filePath: "",
      fileSize: 0,
      fileMtimeMs: 0,
      title: "remote",
      preview: "",
      createdAt: null,
      updatedAt: null,
      messageCount: 0,
      pinned: false,
      customTitle: null,
      remote: true,
      remotePath: "/home/u/.dsh/sessions/-tmp-ws/s-1/session.jsonl.zstd",
    };
    const localMeta: SessionMeta = { ...remoteMeta, engine: "omp", sessionId: "local-1", remote: false, remotePath: undefined };
    useChatStore.setState({ sessions: [remoteMeta, localMeta] });

    await useChatStore.getState().deleteSession("dsh", "remote-1");
    expect(ipc.deleteRemoteSession).toHaveBeenCalledWith(
      WS,
      "dsh",
      "remote-1",
      "/home/u/.dsh/sessions/-tmp-ws/s-1/session.jsonl.zstd",
    );
    expect(ipc.deleteSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().sessions.map((s) => s.sessionId)).toEqual(["local-1"]);

    await useChatStore.getState().deleteSession("omp", "local-1");
    expect(ipc.deleteSession).toHaveBeenCalledWith("omp", "local-1");
    const opencode = { ...localMeta, engine: "opencode", filePath: "opencode.db\u001flocal-1" };
    useChatStore.setState({ sessions: [opencode] });
    await useChatStore.getState().deleteSession("opencode", "local-1", opencode);
    expect(ipc.deleteSession).toHaveBeenCalledWith("opencode", "local-1", {
      workspacePath: WS,
      filePath: opencode.filePath,
    });
    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("preserves the active Claude session when native deletion or rename is refused", async () => {
    const meta: SessionMeta = {
      engine: "claude", sessionId: "busy-native", workspacePath: WS,
      filePath: "/tmp/busy-native.jsonl", fileSize: 1, fileMtimeMs: 1,
      title: "原名", customTitle: null, preview: "", createdAt: 1, updatedAt: 1,
      messageCount: 1, pinned: false,
    };
    const key = "claude/busy-native";
    const current = { ...EMPTY_SESSION, streaming: true };
    const tab = { engine: "claude", sessionId: "busy-native", workspacePath: WS };
    useChatStore.setState({ sessions: [meta], openTabs: [tab], active: tab,
      bySession: { [key]: current }, streamingByKey: { [key]: true } });
    vi.mocked(ipc.deleteSession).mockRejectedValueOnce("CCGUI_SESSION_NATIVE_BUSY: running");
    await useChatStore.getState().deleteSession("claude", "busy-native");
    expect(useChatStore.getState().sessions).toEqual([meta]);
    expect(useChatStore.getState().openTabs).toEqual([tab]);
    expect(useChatStore.getState().bySession[key]).toBe(current);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().actionError).toBeTruthy();
    vi.mocked(ipc.renameSession).mockRejectedValueOnce("CCGUI_SESSION_NATIVE_BUSY: saving");
    await useChatStore.getState().renameSession("claude", "busy-native", "新名");
    expect(useChatStore.getState().sessions[0].title).toBe("原名");
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("archiveSession hides the row, closes its tab, and remembers the key", async () => {
    const meta: SessionMeta = {
      engine: "codex",
      sessionId: "archive-1",
      workspacePath: WS,
      filePath: "/tmp/archive-1.jsonl",
      fileSize: 1,
      fileMtimeMs: 1,
      title: "archive me",
      preview: "",
      createdAt: 1,
      updatedAt: 2,
      messageCount: 1,
      pinned: false,
      customTitle: null,
    };
    const tab = { engine: meta.engine, sessionId: meta.sessionId, workspacePath: WS };
    useChatStore.setState({
      sessions: [meta],
      openTabs: [tab],
      active: tab,
      bySession: { "codex/archive-1": { ...EMPTY_SESSION } },
    });

    await useChatStore.getState().archiveSession(meta);

    expect(ipc.archiveSession).toHaveBeenCalledWith(meta);
    expect(useChatStore.getState().sessions).toEqual([]);
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().archivedSessionKeys["codex/archive-1"]).toBe(true);
    expect(useChatStore.getState().bySession["codex/archive-1"]).toBeUndefined();
  });

  it("pinModels(updates, false) 只更新内存 models,不触碰 persisted 默认", async () => {
    vi.mocked(ipc.updateAppSettings).mockClear();
    await useChatStore.getState().pinModels({ omp: "remote-only-model" }, false);
    expect(useChatStore.getState().models.omp).toBe("remote-only-model");
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  });

  it("pinModels 默认 persist:写 settings.defaultModels", async () => {
    vi.mocked(ipc.updateAppSettings).mockClear();
    await useChatStore.getState().pinModels({ omp: "m1" });
    expect(useChatStore.getState().models.omp).toBe("m1");
    expect(ipc.updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ defaultModels: expect.objectContaining({ omp: "m1" }) }),
    );
  });

  it("does not redirect compaction for a closed session into the foreground", async () => {
    const tab = { engine: "claude", sessionId: "foreground", workspacePath: WS };
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: {
      "claude/foreground": { ...EMPTY_SESSION },
    } });
    const compact = useChatStore.getState().compactContext("claude/closed");
    expect(useChatStore.getState().bySession["claude/closed"]).toBeUndefined();
    await compact;
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it("uses the original usage key and leaves a later compaction marker intact", async () => {
    const key = "claude/first";
    const tab = { engine: "claude", sessionId: "first", workspacePath: WS };
    const other = { ...tab, sessionId: "second" };
    useChatStore.setState({ active: tab, openTabs: [tab, other], bySession: {
      [key]: { ...EMPTY_SESSION }, "claude/second": { ...EMPTY_SESSION },
    } });
    const compact = useChatStore.getState().compactContext(key);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalled());
    vi.mocked(ipc.loadSessionPage).mockClear();
    const compaction = { automatic: false, startedAt: Date.now(), trigger: "manual" as const };
    useChatStore.setState(s => ({
      active: other, openTabs: [other], streamingByKey: {},
      bySession: { ...s.bySession, [key]: { ...s.bySession[key], streaming: false, compaction } },
    }));
    await compact;
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("claude", "first", 100);
    expect(useChatStore.getState().bySession[key].compaction).toBe(compaction);
  });

  it("compactContext sends /compact and invokes refreshSessionUsage after compaction finishes", async () => {
    const tab = { engine: "claude", sessionId: "sess-compact", workspacePath: WS };
    const key = "claude/sess-compact";
    useChatStore.setState({
      activeEngine: "claude",
      openTabs: [tab],
      active: tab,
      bySession: {
        [key]: {
          ...EMPTY_SESSION,
          usage: { inputTokens: 50000, outputTokens: 5000 },
        },
      },
      streamingByKey: {},
    });

    const newUsage = { inputTokens: 10000, outputTokens: 1000 };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        {
          seq: 2,
          role: "assistant",
          text: "compacted",
          ts: "2026-09-10T12:00:00Z",
          usage: newUsage,
        },
      ] as any,
      nextBefore: null,
      subagentHistory: [],
    });

    const compactPromise = useChatStore.getState().compactContext(key, { trigger: "threshold" });
    expect(useChatStore.getState().bySession[key]?.compaction).toMatchObject({
      automatic: false,
      trigger: "threshold",
    });

    // Verify /compact message was sent
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "/compact" }),
    ));

    // Simulate completion by clearing streamingByKey
    useChatStore.setState({
      streamingByKey: {},
      bySession: {
        ...useChatStore.getState().bySession,
        [key]: {
          ...useChatStore.getState().bySession[key]!,
          streaming: false,
        },
      },
    });

    await compactPromise;

    expect(ipc.loadSessionPage).toHaveBeenCalledWith("claude", "sess-compact", 100);
    expect(useChatStore.getState().bySession[key]?.usage).toEqual(newUsage);
    expect(useChatStore.getState().bySession[key]?.compaction).toBeNull();
  });
});

describe("remote history routing", () => {
  const session: SessionMeta = {
    engine: "codex", sessionId: "external", workspacePath: WS, remote: true,
    filePath: "", fileSize: 0, fileMtimeMs: 0, title: "远端", preview: "",
    createdAt: null, updatedAt: null, messageCount: 0, pinned: false, customTitle: null,
  };

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.loadSessionPage).mockClear();
    vi.mocked(ipc.loadRemoteSessionPage).mockClear();
    vi.mocked(ipc.deleteRemoteSession).mockClear();
    useChatStore.setState({ sessions: [session] });
  });

  it("does not load a local transcript for an external row without a remote path", async () => {
    await useChatStore.getState().selectSession(session.engine, session.sessionId, WS);
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.loadRemoteSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession["codex/external"].messages).toEqual([]);
  });

  it("does not remove an external row or a local file when remote deletion is unavailable", async () => {
    await useChatStore.getState().deleteSession(session.engine, session.sessionId);
    expect(ipc.deleteSession).not.toHaveBeenCalled();
    expect(ipc.deleteRemoteSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().sessions).toEqual([session]);
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("preserves the visible remote transcript when a summary-only source cannot reload", async () => {
    const history = [{ seq: 1, role: "assistant" as const, text: "已有消息🙂", ts: null }];
    useChatStore.setState({ bySession: { "codex/external": { ...EMPTY_SESSION, messages: history } } });
    const onAccepted = vi.fn();
    await useChatStore.getState().reloadSession(session, { onAccepted });
    expect(onAccepted).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession["codex/external"].messages).toEqual(history);
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("does not switch a closed remote session usage refresh to the local history", async () => {
    const remotePath = "/remote/history.jsonl";
    useChatStore.setState({
      sessions: [{ ...session, remotePath }],
      bySession: { "codex/external": { ...EMPTY_SESSION } },
    });
    await useChatStore.getState().refreshSessionUsage("codex/external");
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(ipc.loadRemoteSessionPage).toHaveBeenCalledWith(WS, "codex", "external", remotePath, 100, undefined);
  });
});
