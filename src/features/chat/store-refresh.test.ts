import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { deriveEditedFiles } from "./components/agent-task-steps";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type PlanReview, type SessionPage, type SessionMeta } from "@/lib/ipc";
import { COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { useChatStore } from "./store";
import { OPEN_TABS_KEY, persistTabs } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";
import { selectActiveMonitorStatuses } from "./active-monitor";
import { listenEngineEvents } from "@/lib/events";
import { handleEngineEvents } from "./store/engine-events";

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

  it("reconciles a reattributed Windows Antigravity tab before reopening and sending", async () => {
    const root = "D:\\";
    const project = "D:\\Projects\\demo";
    const tab = { engine: "agy", sessionId: "agy-resume", workspacePath: root };
    const pending = { engine: "agy", sessionId: null, workspacePath: root };
    useChatStore.setState({
      active: tab,
      activeEngine: "agy",
      openTabs: [tab, pending],
      drafts: { "agy/agy-resume": "draft" },
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta(tab.sessionId), ...tab, workspacePath: project, filePath: "session.db" },
    ]);

    await useChatStore.getState().refreshSessions();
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
