import { usageBreakdown } from "./components/usage-breakdown";
import { turnPerformance } from "./components/turn-performance";
import { parseUsage } from "./usage";
import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionPage, type SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { useChatStore } from "./store";
import { EMPTY_SESSION, routeRun, runRouting } from "./store/stream";
import { listenComputerUseEscape } from "@/lib/events";
import { handleEngineEvents, settledRuns } from "./store/engine-events";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";

describe("reloadSession renders the edited native history", () => {
  const target: SessionMeta = {
    engine: "omp", sessionId: "edited", workspacePath: WS,
    filePath: "/home/me/.omp/agent/sessions/ws/timestamp_edited.jsonl",
    fileSize: 10, fileMtimeMs: 1, title: "Edited session", preview: "",
    createdAt: 1, updatedAt: 1, messageCount: 2, pinned: false, customTitle: null,
  };
  const key = "omp/edited";
  const row = (seq: number, text: string) => ({ seq, role: "assistant", text, ts: null });

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    useChatStore.setState({ sessions: [target], actionError: null });
  });

  const billed = {
    input_tokens: 100, cache_read_input_tokens: 100, output_tokens: 30, total_tokens: 230,
    model_context_window: 1_000,
    context_usage: { input_tokens: 90, cache_read_input_tokens: 10, output_tokens: 20, total_tokens: 120 },
  };
  const latest = { ...row(2, "Answer"), usage: billed };
  const page = { messages: [latest], nextBefore: null, subagentHistory: [] };

  it.each(["initial", "reload", "refresh"] as const)(
    "keeps 230 billed tokens separate from 120 occupied on %s", async (action) => {
      const load = vi.mocked(ipc.loadSessionPage);
      if (action === "initial") {
        load.mockResolvedValueOnce(page);
        await useChatStore.getState().selectSession(target.engine, target.sessionId, WS);
      } else if (action === "reload") {
        load.mockResolvedValueOnce({ ...page, nextBefore: 2 }).mockResolvedValueOnce({
          ...page, messages: [{ ...row(1, "Earlier"), usage: { total_tokens: 110 } }],
        });
        await useChatStore.getState().reloadSession(target);
        expect(load).toHaveBeenCalledTimes(2);
      } else {
        useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [latest] } } });
        load.mockResolvedValueOnce({ ...page, messages: [], latestUsage: billed });
        await useChatStore.getState().refreshSessionUsage(key);
      }
      const session = useChatStore.getState().bySession[key];
      const reply = session.messages.at(-1)?.usage;
      expect(reply).toEqual(billed);
      expect(parseUsage(reply)).toMatchObject({ input: 100, cacheRead: 100, output: 30, total: 230 });
      expect(turnPerformance(reply, null).cacheHitPercent).toBe(50);
      expect(parseUsage(session.usage)).toMatchObject({ total: 120, contextWindow: 1_000 });
      expect(usageBreakdown(session.usage, 1_000)?.pct).toBe(12);
    },
  );

  it.each(["same", "edited prompt", "edited reply", "recount", "reasoning changed"] as const)(
    "retains measured speed only for an unchanged turn on reload (%s)", async change => {
      const prompt = { ...row(1, "Question"), role: "user" };
      const measured = { ...latest, generationMs: 300, generationOutputTokens: 30 };
      useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [prompt, measured] } } });
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
        ...page,
        messages: [
          change === "edited prompt" ? { ...prompt, text: "Another question" } : prompt,
          { ...latest, ...(change === "edited reply" && { text: "Edited" }),
            ...(change === "reasoning changed" && { usage: { ...billed, reasoning_output_tokens: 4 } }),
            ...(change === "recount" && { usage: { ...billed, output_tokens: 20 } }) },
        ],
      });
      await useChatStore.getState().reloadSession(target);
      const reply = useChatStore.getState().bySession[key].messages.at(-1)!;
      expect(reply.generationMs).toBe(change === "same" ? 300 : undefined);
      expect(reply.generationOutputTokens).toBe(change === "same" ? 30 : undefined);
    },
  );

  it.each(["old", "saved"])("drops timing if the %s transcript has duplicate reply ordinals", async side => {
    const prompt = { ...row(1, "Question"), role: "user" };
    const measured = { ...latest, generationMs: 300, generationOutputTokens: 30 };
    useChatStore.setState({ bySession: { [key]: {
      ...EMPTY_SESSION, messages: [prompt, ...(side === "old" ? [latest] : []), measured],
    } } });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      ...page, messages: [prompt, latest, ...(side === "saved" ? [{ ...latest }] : [])],
    });
    await useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key].messages.every(row => row.generationMs == null)).toBe(true);
  });

  it.each(["removed", "reused", "published"])("rejects an in-flight occupancy refresh after the session is %s", async mode => {
    const pending = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION } } });
    const read = useChatStore.getState().refreshSessionUsage(key);
    const replacement = { ...EMPTY_SESSION, usage: mode === "published" ? { total_tokens: 555 } : null };
    useChatStore.setState({ bySession: mode === "removed" ? {} : { [key]: replacement } });
    pending.resolve(page);
    await read;
    expect(useChatStore.getState().bySession[key]).toBe(mode === "removed" ? undefined : replacement);
  });

  it("keeps measured speed when native history omits the launch provider prefix", async () => {
    const prompt = { ...row(1, "Question"), role: "user" };
    const measured = { ...latest, model: "channel/model-x", generationMs: 300, generationOutputTokens: 30 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [prompt, measured] } } });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      ...page, messages: [prompt, { ...latest, model: "model-x" }],
    });
    await useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key].messages.at(-1)).toMatchObject({
      generationMs: 300, generationOutputTokens: 30,
    });
  });

  it.each(["initial", "reload"] as const)("preserves newer occupancy during the %s read", async (action) => {
    const pending = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const loading = action === "initial"
      ? useChatStore.getState().selectSession(target.engine, target.sessionId, WS)
      : useChatStore.getState().reloadSession(target);
    const current = useChatStore.getState().bySession[key];
    const usage = { total_tokens: 145, model_context_window: 2_000 };
    useChatStore.setState({ bySession: { [key]: { ...current, usage } } });
    pending.resolve(page);
    await loading;
    expect(useChatStore.getState().bySession[key].usage).toBe(usage);
    expect(useChatStore.getState().bySession[key].messages.at(-1)?.usage).toEqual(billed);
  });

  it("replaces edited and deleted rows across all already-visible pages without disturbing another session", async () => {
    const otherTab = { engine: "codex", sessionId: "other", workspacePath: WS };
    const other = { ...EMPTY_SESSION, messages: [row(1, "Other conversation")] };
    const oldMessages = Array.from({ length: 650 }, (_, index) => row(index + 1, "Stale reply"));
    const queue = [{ id: "q", text: "Keep queued input", images: [], queuedAt: 1 }];
    useChatStore.setState({
      active: otherTab, openTabs: [otherTab], drafts: { [key]: "Keep my draft" },
      bySession: {
        [key]: { ...EMPTY_SESSION, messages: oldMessages, nextBefore: 1, activeModel: "provider/model", activeEffort: "high", activeProvider: "channel", queue },
        "codex/other": other,
      },
    });
    const native = Array.from({ length: 720 }, (_, index) => row(index + 1, `Edited reply ${index + 1}`));
    vi.mocked(ipc.loadSessionPage).mockImplementation(async (_engine, _id, limit = 100, before) => {
      const end = before == null ? native.length : native.findIndex((message) => message.seq >= before);
      const start = Math.max(0, end - limit);
      return { messages: native.slice(start, end), nextBefore: start > 0 ? native[start].seq : null, subagentHistory: [] };
    });

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(state.bySession[key].messages.map((message) => message.text)).toEqual(native.slice(70).map((message) => message.text));
    expect(state.bySession[key].nextBefore).toBe(71);
    expect(state.bySession[key]).toMatchObject({ loading: false, activeModel: "provider/model", activeEffort: "high", activeProvider: "channel" });
    expect(state.bySession[key].queue).toBe(queue);
    expect(state.bySession["codex/other"]).toBe(other);
    expect(state.active).toBe(otherTab);
    expect(state.openTabs).toEqual([otherTab]);
    expect(state.drafts[key]).toBe("Keep my draft");
  });

  it("keeps the previous render intact while loading and after a read failure", async () => {
    const messages = [row(1, "Existing answer")];
    const usage = { input_tokens: 42 };
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages, usage } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key].messages).toBe(messages);
    expect(useChatStore.getState().bySession[key].loading).toBe(true);
    pending.reject(new Error("Transcript was removed"));
    await refresh;
    expect(useChatStore.getState().bySession[key].messages).toBe(messages);
    expect(useChatStore.getState().bySession[key].usage).toBe(usage);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
    expect(useChatStore.getState().actionError).toContain("Transcript was removed");
  });

  it("does not replace a live turn that starts while the file is being read", async () => {
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Before refresh")] } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    const current = useChatStore.getState().bySession[key];
    const live = [row(1, "Before refresh"), { ...row(2, "New live answer"), live: true }];
    useChatStore.setState({ bySession: { [key]: { ...current, messages: live, streaming: true } }, streamingByKey: { [key]: true } });
    pending.resolve({ messages: [row(1, "Old disk snapshot")], nextBefore: null, subagentHistory: [] });
    await refresh;
    expect(useChatStore.getState().bySession[key].messages).toBe(live);
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
  });

  it("does not resurrect a session removed while refresh is in flight", async () => {
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Before deletion")] } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    useChatStore.setState({ bySession: {}, sessions: [] });
    pending.resolve({ messages: [row(1, "Deleted transcript")], nextBefore: null, subagentHistory: [] });
    await refresh;
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("an empty edited transcript clears the old messages and token usage", async () => {
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Removed answer")], usage: { input_tokens: 42 }, turnUsage: { output_tokens: 8 } } } });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [], nextBefore: null, subagentHistory: [] });
    await useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key]).toMatchObject({ messages: [], usage: null, turnUsage: null, nextBefore: null, loading: false });
  });
});

describe("reloadSession on a session that still shows as running", () => {
  const target: SessionMeta = {
    engine: "claude", sessionId: "stuck", workspacePath: WS,
    filePath: "/home/me/.claude/projects/ws/stuck.jsonl",
    fileSize: 10, fileMtimeMs: 1, title: "Stuck session", preview: "",
    createdAt: 1, updatedAt: 1, messageCount: 2, pinned: false, customTitle: null,
  };
  const key = "claude/stuck";
  const tab = { engine: "claude", sessionId: "stuck", workspacePath: WS };
  const row = (seq: number, text: string, live = false) => ({ seq, role: "assistant", text, ts: null, ...(live ? { live } : {}) });

  beforeEach(() => {
    resetStore();
    runRouting.clear();
    vi.mocked(ipc.liveRuns).mockReset();
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    useChatStore.setState({
      sessions: [target],
      actionError: null,
      bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Half an answer", true)], streaming: true } },
      streamingByKey: { [key]: true },
    });
  });

  afterEach(() => {
    runRouting.clear();
    useChatStore.setState({ actionError: null, bySession: {}, streamingByKey: {} });
  });

  it("settles a run the host no longer runs and shows the turns written after it", async () => {
    routeRun("run-dead", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [row(1, "Full answer"), row(2, "Follow-up after a background task")],
      nextBefore: null,
      subagentHistory: [],
    });

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.liveRuns).toHaveBeenCalledWith(["run-dead"]);
    expect(runRouting.has("run-dead")).toBe(false);
    expect(state.streamingByKey[key]).toBeFalsy();
    expect(state.bySession[key]).toMatchObject({ streaming: false, loading: false });
    expect(state.bySession[key].messages.map((message) => message.text)).toEqual([
      "Full answer",
      "Follow-up after a background task",
    ]);
    expect(state.actionError).toBeNull();
  });

  it("refuses while the host still runs the session's turn", async () => {
    routeRun("run-live", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce(["run-live"]);
    const before = useChatStore.getState().bySession[key];

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-live")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key]).toBe(before);
    expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("keeps the session running when the host cannot answer", async () => {
    routeRun("run-unknown", key);
    vi.mocked(ipc.liveRuns).mockRejectedValueOnce(new Error("host unreachable"));

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-unknown")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.actionError).toContain("host unreachable");
  });

  it("leaves a turn that starts during the host check running", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    routeRun("run-new", key);
    answer.resolve([]);
    await refresh;

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-new")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key].streaming).toBe(true);
    expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("does not ask the host while a send still waits for its run id", async () => {
    await useChatStore.getState().reloadSession(target);

    expect(ipc.liveRuns).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  const event = { engine: "claude", sessionId: "stuck" } as const;
  const texts = () => useChatStore.getState().bySession[key].messages.map((message) => message.text);
  const emptyPage = { messages: [], nextBefore: null, subagentHistory: [] };

  describe("sends that wait for their acknowledgment", () => {
    beforeEach(() => {
      vi.mocked(ipc.loadSessionPage).mockResolvedValue(emptyPage);
      useChatStore.setState({ activeEngine: "claude", openTabs: [tab], active: tab });
    });

    it("keeps a send whose provisional run id the host does not know yet", async () => {
      useChatStore.setState({
        bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Earlier answer")] } },
        streamingByKey: {},
      });
      const finished: string[] = [];
      const dispose = registerTurnHooks("test.refresh-unacked", {
        afterTurn: (turn) => { finished.push(turn.status); },
      });
      const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
      vi.mocked(ipc.liveRuns).mockResolvedValue([]);
      try {
        const sending = useChatStore.getState().send("Next question", []);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
        const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
        expect(runRouting.get(runId)).toBe(key);

        await useChatStore.getState().reloadSession(target);

        let state = useChatStore.getState();
        expect(ipc.liveRuns).not.toHaveBeenCalled();
        expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
        expect(runRouting.get(runId)).toBe(key);
        expect(state.streamingByKey[key]).toBe(true);
        expect(texts()).toContain("Next question");

        launch.resolve({ runId, sessionId: "stuck" });
        await sending;
        handleEngineEvents([
          { ...event, runId, seq: 1, kind: "delta", data: "Fresh reply" },
          { ...event, runId, seq: 2, kind: "done", data: { usage: null } },
        ], engineDeps());
        await Promise.resolve();

        state = useChatStore.getState();
        expect(texts()).toEqual(["Earlier answer", "Next question", "Fresh reply"]);
        expect(state.streamingByKey[key]).toBeFalsy();
        expect(finished).toEqual(["completed"]);
      } finally {
        launch.resolve({ runId: "unused", sessionId: null });
        dispose();
        vi.mocked(ipc.liveRuns).mockReset();
      }
    });

    it.each(["before", "during"] as const)(
      "keeps a replacement still in beforeTurn when it starts %s the host check", async (when) => {
        routeRun("run-dead", key);
        const preparation = Promise.withResolvers<void>();
        let preparing = 0;
        const dispose = registerTurnHooks("test.refresh-before-turn", {
          beforeTurn: () => {
            preparing++;
            return preparation.promise;
          },
        });
        const answer = Promise.withResolvers<string[]>();
        vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
        let sending: Promise<boolean> | undefined;
        try {
          if (when === "before") {
            sending = useChatStore.getState().send("Replacement", []);
            await vi.waitFor(() => expect(preparing).toBe(1));
          }
          const refresh = useChatStore.getState().reloadSession(target);
          if (when === "during") {
            sending = useChatStore.getState().send("Replacement", []);
            await vi.waitFor(() => expect(preparing).toBe(1));
          }
          answer.resolve([]);
          await refresh;

          const state = useChatStore.getState();
          if (when === "before") expect(ipc.liveRuns).not.toHaveBeenCalled();
          expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
          expect(runRouting.get("run-dead")).toBe(key);
          expect(state.streamingByKey[key]).toBe(true);
          expect(state.bySession[key].streaming).toBe(true);
          expect(texts()).toContain("Replacement");
        } finally {
          preparation.resolve();
          await sending;
          dispose();
        }
      });
  });

  it("discards a host answer when the same run resumes and streams during the check", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    handleEngineEvents([
      { ...event, runId: "run-dead", seq: 1, kind: "turn_resumed", data: null },
      { ...event, runId: "run-dead", seq: 2, kind: "delta", data: " and fresh text" },
    ], engineDeps());
    answer.resolve([]);
    await refresh;

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-dead")).toBe(key);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
    handleEngineEvents([{ ...event, runId: "run-dead", seq: 3, kind: "done", data: { usage: null } }], engineDeps());
    expect(texts().join("")).toContain("and fresh text");
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it("discards a host answer when a replacement starts and finishes during the check", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    handleEngineEvents([
      { ...event, runId: "run-quick", seq: 1, kind: "delta", data: "Quick reply" },
      { ...event, runId: "run-quick", seq: 2, kind: "done", data: { usage: null } },
    ], engineDeps());
    expect(runRouting.has("run-quick")).toBe(false);
    answer.resolve([]);
    await refresh;

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-dead")).toBe(key);
    expect(texts().join("")).toContain("Quick reply");
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("retires only the questions and tool approvals of the confirmed dead run", async () => {
    const card = (seq: number, runId: string, permission = false) => ({
      seq, role: "question", text: permission ? "Bash" : "Pick one", ts: null,
      question: {
        runId, requestId: `req-${seq}`, questions: [],
        ...(permission ? { permission: { toolName: "Bash", input: { command: "ls" } } } : {}),
        status: "pending" as const,
      },
    });
    useChatStore.setState({
      bySession: {
        [key]: {
          ...EMPTY_SESSION,
          streaming: true,
          messages: [row(1, "Half an answer", true), card(2, "run-dead"), card(3, "run-dead", true), card(4, "run-elsewhere")],
        },
      },
    });
    routeRun("run-dead", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [row(1, "Full answer")], nextBefore: null, subagentHistory: [] });

    await useChatStore.getState().reloadSession(target);

    const messages = useChatStore.getState().bySession[key].messages;
    expect(messages.filter((message) => message.question?.status === "pending").map((message) => message.question?.runId))
      .toEqual(["run-elsewhere"]);
    expect(messages.map((message) => message.text)).toEqual(["Full answer", "Pick one"]);
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("refreshes the requested window even when an older page is loading", async () => {
    const older = Promise.withResolvers<SessionPage>();
    const { loadEarlier, reloadSession } = useChatStore.getState();
    useChatStore.setState((s) => ({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...s.bySession[key], nextBefore: 10 } },
    }));
    routeRun("stuck", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(older.promise)
      .mockResolvedValueOnce({ ...emptyPage, messages: [row(1, "Fresh")] });

    const paging = loadEarlier();
    await reloadSession(target);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("claude", "stuck", 101, null, true);
    older.resolve({ ...emptyPage, messages: [row(1, "Stale")] });
    await paging;
    expect(texts()).toEqual(["Fresh"]);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
  });

  it("never overwrites a whole follow-up between host confirmation and reading history", async () => {
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);
    routeRun("parked", key);
    const reload = useChatStore.getState().reloadSession(target);
    answer.resolve([]);
    queueMicrotask(() => handleEngineEvents([
      { ...event, runId: "parked", seq: 1, kind: "turn_resumed", data: null },
      { ...event, runId: "parked", seq: 2, kind: "delta", data: "续答🙂" },
      { ...event, runId: "parked", seq: 3, kind: "done", data: {} },
    ], engineDeps()));
    await reload;
    expect(texts().join("")).toContain("续答🙂");
  });

  it("keeps both recovered run identities through eviction and a new send to a parked Claude run", async () => {
    routeRun("first", key);
    routeRun("second", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({ ...emptyPage, messages: [row(1, "Saved")] });
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const { reloadSession, closeTab, selectSession, send } = useChatStore.getState();
    await reloadSession(target);
    closeTab("claude", "stuck", WS);
    for (let i = 0; i < 4; i++) {
      await selectSession("claude", "other-" + i, WS);
      closeTab("claude", "other-" + i, WS);
    }
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    for (const runId of ["first", "second"]) {
      handleEngineEvents([{ ...event, runId, seq: 1, kind: "delta", data: "late" }], engineDeps());
      expect(runRouting.has(runId)).toBe(false);
      expect(settledRuns.get(runId)?.evictedKey).toBe(key);
    }
    await selectSession("claude", "stuck", WS);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "second", sessionId: "stuck" });
    await send("New question", []);
    handleEngineEvents([
      { ...event, runId: "second", seq: 2, kind: "turn_resumed", data: null },
      { ...event, runId: "second", seq: 3, kind: "delta", data: "Fresh answer" },
      { ...event, runId: "second", seq: 4, kind: "done", data: {} },
    ], engineDeps());
    expect(texts()).toEqual(["Saved", "New question", "Fresh answer"]);
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it.each(["before", "after"])("keeps a replacement when old done beats Stop, refreshing %s launch ACK", async (when) => {
    routeRun("old", key);
    const stop = Promise.withResolvers<boolean>();
    const ack = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const { interrupt, send, reloadSession } = useChatStore.getState();
    const stopping = interrupt();
    const sending = send("Replacement", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const result = { runId, sessionId: "stuck" };
    try {
      handleEngineEvents([{ ...event, runId: "old", seq: 1, kind: "done", data: {} }], engineDeps());
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      stop.resolve(true);
      await stopping;
      if (when === "after") {
        ack.resolve(result);
        await sending;
      }
      // Even a stale idle indicator must not authorize a disk replacement.
      useChatStore.setState((s) => ({
        streamingByKey: {}, bySession: { [key]: { ...s.bySession[key], streaming: false } },
      }));
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([runId]);
      vi.mocked(ipc.loadSessionPage).mockClear();
      await reloadSession(target);
      expect(ipc.liveRuns).toHaveBeenCalledTimes(when === "after" ? 1 : 0);
      expect(ipc.loadSessionPage).not.toHaveBeenCalled();
      expect(texts()).toContain("Replacement");
    } finally {
      stop.resolve(true);
      ack.resolve(result);
      await Promise.all([sending, stopping]);
      handleEngineEvents([{ ...event, runId, seq: 1, kind: "done", data: {} }], engineDeps());
    }
  });

  it("ignores the host reply after another client archives the session", async () => {
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    routeRun("archived", key);
    const onAccepted = vi.fn();
    const reload = useChatStore.getState().reloadSession(target, { onAccepted });
    vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([target]);
    await useChatStore.getState().refreshSessions();
    answer.resolve([]);
    await reload;
    expect(onAccepted).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
  });

  describe("the selection callback", () => {
    it.each([
      ["the host still runs the turn", () => vi.mocked(ipc.liveRuns).mockResolvedValueOnce(["run-x"])],
      ["the host check fails", () => vi.mocked(ipc.liveRuns).mockRejectedValueOnce(new Error("host unreachable"))],
    ])("is not called when %s", async (_case, answer) => {
      routeRun("run-x", key);
      answer();
      const onAccepted = vi.fn();

      await useChatStore.getState().reloadSession(target, { onAccepted });

      expect(onAccepted).not.toHaveBeenCalled();
      expect(useChatStore.getState().actionError).toBeTruthy();
    });

    it("is called once the refresh is accepted", async () => {
      routeRun("run-dead", key);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);
      const onAccepted = vi.fn(() => {
        expect(useChatStore.getState().bySession[key].loading).toBe(true);
      });

      await useChatStore.getState().reloadSession(target, { onAccepted });

      expect(onAccepted).toHaveBeenCalledTimes(1);
    });
  });

  it("drops the check when the session is deleted while the host is asked", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    const onAccepted = vi.fn();

    const refresh = useChatStore.getState().reloadSession(target, { onAccepted });
    await useChatStore.getState().deleteSession("claude", "stuck");
    answer.resolve([]);
    await refresh;

    const state = useChatStore.getState();
    expect(state.bySession[key]).toBeUndefined();
    expect(state.streamingByKey[key]).toBeUndefined();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(onAccepted).not.toHaveBeenCalled();
    expect(state.actionError).toBeNull();
  });

  describe("the global Esc-to-stop", () => {
    beforeEach(() => vi.mocked(ipc.computerUseSetActive!).mockClear());

    it("targets the remaining computer-use run after sidebar recovery, even if a third chat finishes", async () => {
      await useChatStore.getState().init();
      const escape = vi.mocked(listenComputerUseEscape).mock.calls.at(-1)![0];
      const other = { ...target, sessionId: "other" };
      useChatStore.setState((s) => ({
        sessions: [target, other], active: { ...tab, sessionId: "other" }, openTabs: [tab, { ...tab, sessionId: "other" }],
        bySession: {
          [key]: { ...EMPTY_SESSION, streaming: true },
          "claude/other": { ...EMPTY_SESSION, streaming: true, activeComputerUse: true, computerUseRunId: "driving" },
        },
        streamingByKey: { ...s.streamingByKey, [key]: true, "claude/other": true },
      }));
      routeRun("stale", key);
      routeRun("driving", "claude/other");
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValue(emptyPage);
      await useChatStore.getState().reloadSession(target, {
        onAccepted: () => void useChatStore.getState().selectSession("claude", "stuck", WS),
      });
      expect(useChatStore.getState().active?.sessionId).toBe("stuck");
      handleEngineEvents([{ ...event, sessionId: "third", runId: "third", seq: 1, kind: "done", data: {} }], engineDeps());
      expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
      escape();
      await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false));
      expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith("driving");
      expect(useChatStore.getState().streamingByKey["claude/other"]).toBeFalsy();
    });

    it("is released when refresh settles the last computer-use turn", async () => {
      useChatStore.setState((s) => ({
        bySession: { [key]: { ...s.bySession[key], activeComputerUse: true } },
      }));
      routeRun("run-dead", key);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);

      await useChatStore.getState().reloadSession(target);

      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false);
    });

    it("stays armed while another computer-use turn still runs", async () => {
      const other = "claude/other";
      useChatStore.setState((s) => ({
        bySession: {
          [key]: { ...s.bySession[key], activeComputerUse: true },
          [other]: { ...EMPTY_SESSION, streaming: true, activeComputerUse: true },
        },
        streamingByKey: { [key]: true, [other]: true },
      }));
      routeRun("run-dead", key);
      routeRun("run-other", other);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);

      await useChatStore.getState().reloadSession(target);

      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(ipc.computerUseSetActive).not.toHaveBeenCalled();
    });
  });
});
