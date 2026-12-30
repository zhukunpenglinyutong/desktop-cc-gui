import { KEY, TAB, META, dispatch, tool, status, page, setup } from "./subagent-status-fixture";
import { describe, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionPage } from "@/lib/ipc";
import { deriveAgentTaskSteps } from "../components/agent-task-steps";
import { EMPTY_SESSION } from "./stream";

describe("refreshSubagentStatus read budget", () => {
  const completedWait = (seq: number) =>
    tool(seq, { op: "wait" }, { details: { jobs: [{ id: "Worker", status: "completed" }] } });

  it("stops polling a job whose completion never reaches the transcript", async () => {
    const { actions, loadHistoryPage } = setup();
    loadHistoryPage.mockResolvedValue(page([dispatch()]));

    await actions.refreshSubagentStatus(KEY);
    await vi.advanceTimersByTimeAsync(60 * 60_000);

    // The retry ends at some bound; the next done / tab revisit re-arms it.
    expect(vi.getTimerCount()).toBe(0);
    expect(loadHistoryPage.mock.calls.length).toBeLessThan(30);
  });

  it("does not re-read on cached selection or done when no agent is still running", async () => {
    const { actions, loadHistoryPage } = setup([dispatch(), completedWait(2)]);

    for (let i = 0; i < 3; i++) {
      await actions.selectSession(TAB.engine, TAB.sessionId, TAB.workspacePath);
    }
    await actions.refreshSubagentStatus(KEY);

    expect(loadHistoryPage).not.toHaveBeenCalled();
  });

  it("does not re-read a claude session whose Task steps have settled", async () => {
    const { store, actions, loadHistoryPage } = setup();
    const claudeTab = { ...TAB, engine: "claude" };
    const claudeKey = `claude/${TAB.sessionId}`;
    store.setState({
      openTabs: [claudeTab],
      active: claudeTab,
      restoredSessionKeys: { [claudeKey]: true },
      bySession: {
        [claudeKey]: {
          ...EMPTY_SESSION,
          messages: [
            { seq: 1, role: "user", text: "Explore", ts: null },
            {
              seq: 2, role: "tool", text: "Task · Explore repo", ts: null,
              args: { subagent_type: "Explore", description: "Explore repo", prompt: "Look around" },
              result: "done",
            },
            { seq: 3, role: "assistant", text: "Done", ts: null },
          ],
        },
      },
    });

    await actions.selectSession("claude", TAB.sessionId, TAB.workspacePath);
    await actions.refreshSubagentStatus(claudeKey);

    expect(loadHistoryPage).not.toHaveBeenCalled();
  });

  it("reads the page once when opening a session whose agents have settled", async () => {
    vi.spyOn(ipc, "listPlanReviews").mockResolvedValue([]);
    const { actions, loadHistoryPage } = setup([]);
    loadHistoryPage.mockResolvedValue(page([dispatch(), completedWait(2)]));

    await actions.selectSession(TAB.engine, TAB.sessionId, TAB.workspacePath);

    expect(loadHistoryPage).toHaveBeenCalledTimes(1);
  });

  // Live rows carry this machine's clock, transcript rows carry the engine
  // host's (remote / WSL). Here the host is five minutes behind and the job
  // really finished two minutes after the last "running" snapshot.
  it("settles a delivery when the engine host's clock runs behind", async () => {
    const user = (seq: number, ts: string): Message => ({ seq, role: "user", text: "Run", ts });
    const running = { details: { op: "wait", jobs: [{ id: "Worker", status: "running" }] } };
    const live = [
      user(1, "2026-10-28T10:00:00Z"),
      dispatch(2, ["Worker"], "2026-10-28T10:00:01Z"),
      tool(3, { op: "wait" }, running, "2026-10-28T10:02:00Z"),
    ];
    const { store, actions, loadHistoryPage } = setup(live);
    loadHistoryPage.mockResolvedValue(page([
      user(1, "2026-10-28T09:55:00Z"),
      dispatch(2, ["Worker"], "2026-10-28T09:55:01Z"),
      tool(3, { op: "wait" }, running, "2026-10-28T09:57:00Z"),
      status(4, [{ id: "Worker", status: "completed" }], "2026-10-28T09:59:00Z"),
    ]));

    await actions.refreshSubagentStatus(KEY);

    const session = store.getState().bySession[KEY];
    expect(deriveAgentTaskSteps([...session.subagentHistory, ...session.messages], false, "omp")
      .map((step) => step.state)).toEqual(["complete"]);
  });

  it("restarts the full retry budget after cancelling an in-flight read", async () => {
    const { store, actions, loadHistoryPage } = setup();
    await actions.refreshSubagentStatus(KEY);
    await vi.advanceTimersByTimeAsync(2_000 + 10_000 + 17 * 30_000);
    expect(loadHistoryPage).toHaveBeenCalledTimes(20);

    const pending = Promise.withResolvers<SessionPage>();
    loadHistoryPage.mockReturnValueOnce(pending.promise);
    await vi.advanceTimersByTimeAsync(30_000);
    actions.cancelSubagentStatusRefresh(KEY);
    const restarted = actions.refreshSubagentStatus(KEY);
    pending.resolve(page([]));
    await restarted;
    expect(deriveAgentTaskSteps(store.getState().bySession[KEY].messages, false, "omp")[0].state).toBe("active");

    loadHistoryPage.mockResolvedValueOnce(page([status(2, [{ id: "Worker", status: "completed" }])]));
    await vi.advanceTimersByTimeAsync(2_000);

    expect(deriveAgentTaskSteps(store.getState().bySession[KEY].messages, false, "omp")[0].state).toBe("complete");
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("reloadSession with a status read in flight", () => {
  it("keeps the reload when the in-flight read would append a status row", async () => {
    vi.spyOn(ipc, "listPlanReviews").mockResolvedValue([]);
    const { store, actions, loadHistoryPage } = setup([dispatch()]);
    store.setState({ archivedSessionKeys: {} });
    const read = Promise.withResolvers<SessionPage>();
    const reloaded = Promise.withResolvers<SessionPage>();
    loadHistoryPage
      .mockReturnValueOnce(read.promise)
      .mockReturnValueOnce(reloaded.promise);

    const statusRead = actions.refreshSubagentStatus(KEY);
    await vi.advanceTimersByTimeAsync(0);
    expect(loadHistoryPage).toHaveBeenCalledTimes(1);

    const reloading = actions.reloadSession(META);
    await vi.advanceTimersByTimeAsync(0);
    expect(loadHistoryPage).toHaveBeenCalledTimes(2);

    // The read settles while the reload is still waiting on its own page.
    read.resolve(page([status(9, [{ id: "Worker", status: "completed" }], "2026-10-28T00:00:09Z")]));
    await vi.advanceTimersByTimeAsync(0);
    await statusRead;

    reloaded.resolve(page([
      dispatch(),
      { seq: 2, role: "assistant", text: "Restored reply", ts: null },
    ]));
    await reloading;

    const session = store.getState().bySession[KEY];
    expect(session.messages.map((message) => message.role)).toEqual(["tool", "assistant"]);
    expect(session.loading).toBe(false);
    // The reload also re-armed the backoff for the still-running dispatch.
    expect(vi.getTimerCount()).toBe(1);
  });

  it.each([false, true])("resumes polling after a failed reload with an in-flight status read: %s", async (inFlight) => {
    vi.spyOn(ipc, "listPlanReviews").mockResolvedValue([]);
    const { store, actions, loadHistoryPage } = setup();
    store.setState({ archivedSessionKeys: {} });
    const pending = Promise.withResolvers<SessionPage>();
    if (inFlight) loadHistoryPage.mockReturnValueOnce(pending.promise);
    const first = actions.refreshSubagentStatus(KEY);
    if (!inFlight) await first;
    const original = store.getState().bySession[KEY].messages;

    loadHistoryPage.mockRejectedValueOnce(new Error("Temporary transcript read failure"));
    await actions.reloadSession(META);
    if (inFlight) {
      pending.resolve(page([status(2, [{ id: "Worker", status: "completed" }])]));
      await first;
    }

    expect(store.getState().bySession[KEY].messages).toBe(original);
    expect(store.getState().bySession[KEY].loading).toBe(false);
    expect(store.getState().actionError).toContain("Temporary transcript read failure");
    loadHistoryPage.mockResolvedValueOnce(page([status(3, [{ id: "Worker", status: "completed" }])]));
    await vi.advanceTimersByTimeAsync(2_000);

    expect(deriveAgentTaskSteps(store.getState().bySession[KEY].messages, false, "omp")[0].state).toBe("complete");
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("refreshSubagentStatus read guards", () => {
  it("times out a hung read so the poll can continue", async () => {
    const { actions, loadHistoryPage } = setup();
    loadHistoryPage.mockReturnValue(new Promise(() => {}));

    void actions.refreshSubagentStatus(KEY);
    await vi.advanceTimersByTimeAsync(0);
    expect(loadHistoryPage).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(59_999);
    expect(loadHistoryPage).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    // The timed-out read settled the slot and queued the next attempt.
    expect(vi.getTimerCount()).toBe(1);

    await vi.advanceTimersByTimeAsync(2_000);
    expect(loadHistoryPage).toHaveBeenCalledTimes(2);
  });

  it("never reads for an engine that writes no status deliveries", async () => {
    const { store, actions, loadHistoryPage } = setup([dispatch()]);
    const claudeTab = { ...TAB, engine: "claude" };
    const claudeKey = "claude/session-status";
    store.setState({
      openTabs: [claudeTab],
      bySession: { [claudeKey]: { ...EMPTY_SESSION, messages: [dispatch()] } },
    });

    await actions.refreshSubagentStatus(claudeKey);
    await vi.advanceTimersByTimeAsync(60_000);

    expect(loadHistoryPage).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });
});
