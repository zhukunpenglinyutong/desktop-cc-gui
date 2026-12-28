import { KEY, recordOf, deps, draftEvent, reviewEvent, settledEvent, doneEvent, planRows } from "./plan-review-test-fixture";
import { act } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { selectActiveMonitorStatuses } from "./active-monitor";
import { useChatStore } from "./store";
import { handleEngineEvents, settledRuns } from "./store/engine-events";
import { EMPTY_SESSION } from "./store/stream";
import { runRouting } from "./store/stream";

function revisionTransitions() {
  it("a draft event creates a preview card; increments append, replace swaps", () => {
    handleEngineEvents([draftEvent("# 第一段")], deps());
    let rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.status).toBe("draft");
    expect(rows[0].planReview?.complete).toBe(false);

    handleEngineEvents([draftEvent("，第二段")], deps());
    rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.content).toBe("# 第一段，第二段");

    handleEngineEvents([draftEvent("# 全新", true)], deps());
    rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.content).toBe("# 全新");
  });

  it("a plan_review upgrades the draft row in place into an actionable card", () => {
    handleEngineEvents([draftEvent("……"), reviewEvent()], deps());
    const rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.status).toBe("awaiting_review");
    expect(rows[0].planReview?.revision).toBe(1);
    expect(rows[0].planReview?.complete).toBe(true);
    expect(rows[0].planReview?.execPermission).toBe("manual");
  });

  it("a newer revision supersedes the still-open older one", () => {
    handleEngineEvents(
      [reviewEvent(), reviewEvent({ revision: 2, contentHash: "h2", content: "v2" })],
      deps(),
    );
    const rows = planRows();
    expect(rows).toHaveLength(2);
    expect(rows[0].planReview?.status).toBe("superseded");
    expect(rows[0].planReview?.supersededBy).toBe(2);
    expect(rows[1].planReview?.status).toBe("awaiting_review");
  });

  it("settled updates the matching row; unknown identities are ignored", () => {
    handleEngineEvents(
      [reviewEvent(), settledEvent("p-1", 1, "expired"), settledEvent("nope", 9, "expired")],
      deps(),
    );
    const rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.status).toBe("expired");
  });
}

describe("plan review events → store", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    settledRuns.clear();
    runRouting.clear();
    void i18n.changeLanguage("zh");
    useChatStore.setState({
      openTabs: [],
      active: null,
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "帮我做", ts: null }],
        },
      },
      streamingByKey: {},
    });
  });

  revisionTransitions();

  it("a late duplicate plan_review never resurrects a terminal record", () => {
    handleEngineEvents([reviewEvent(), settledEvent("p-1", 1, "approved")], deps());
    handleEngineEvents([reviewEvent()], deps());
    const rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.status).toBe("approved");
  });

  it("a settled event trailing the run's done still lands (expire path)", () => {
    handleEngineEvents([reviewEvent(), doneEvent(), settledEvent("p-1", 1, "expired")], deps());
    expect(planRows()[0].planReview?.status).toBe("expired");
  });

  it("unknown kinds and malformed records are ignored", () => {
    handleEngineEvents(
      [
        {
          runId: "run-1",
          sessionId: "s-1",
          engine: "claude",
          seq: 5,
          kind: "bogus_kind",
          data: {},
        } as never,
        {
          runId: "run-1",
          sessionId: "s-1",
          engine: "claude",
          seq: 6,
          kind: "plan_review",
          data: { planId: "", revision: "x" },
        } as never,
      ],
      deps(),
    );
    expect(planRows()).toHaveLength(0);
  });
});

function historyOrdering() {
  it("does not split a live Markdown row when older reviews arrive between deltas", async () => {
    settledRuns.clear();
    runRouting.clear();
    const event = { engine: "claude", sessionId: "s-1", runId: "markdown-run" };
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce([recordOf({ status: "approved" })]);
    const loading = useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "**前" }], deps());
    await loading;
    handleEngineEvents([
      { ...event, seq: 2, kind: "delta", data: "后**" },
      { ...event, seq: 3, kind: "done", data: { usage: null } },
    ], deps());
    const rows = useChatStore.getState().bySession[KEY].messages;
    expect(rows.map(m => m.text)).toEqual(["重构方案", "**前后**"]);
    expect(rows.map(m => m.seq)).toEqual([1, 2]);
  });

  it.each([false, true])("keeps the newest live plan when history resolves (newest first=%s)", async (reverse) => {
    settledRuns.clear();
    runRouting.clear();
    const latest = recordOf({ revision: 2, reviewKind: "next_turn" });
    const prior = recordOf({ status: "superseded", supersededBy: 2 });
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce(reverse ? [latest, prior] : [prior, latest]);
    const loading = useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    handleEngineEvents([reviewEvent(latest)], deps());
    await loading;
    handleEngineEvents([reviewEvent(prior)], deps());

    const state = useChatStore.getState();
    expect(planRows()).toHaveLength(2);
    expect(planRows().find((m) => m.planReview?.revision === 2)?.planReview).toEqual(latest);
    expect(state.pendingPlanReviewsByKey[KEY]).toEqual([latest]);
    expect(selectActiveMonitorStatuses(state)[KEY]).toBe("plan");
  });

  it("never reopens an older pending plan after a later revision settled", async () => {
    settledRuns.clear();
    runRouting.clear();
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce([recordOf()]);
    const loading = useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    handleEngineEvents([reviewEvent({ revision: 2 }), settledEvent("p-1", 2)], deps());
    await loading;
    handleEngineEvents([reviewEvent()], deps());
    expect(planRows().some((m) => m.planReview?.status === "awaiting_review")).toBe(false);
    expect(useChatStore.getState().pendingPlanReviewsByKey[KEY]).toBeUndefined();
  });

  it("does not replace a live draft with a previous run's plan history", async () => {
    settledRuns.clear();
    runRouting.clear();
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce([recordOf({ runId: "old", status: "approved" })]);
    const loading = useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    handleEngineEvents([draftEvent("新计划")], deps());
    await loading;
    expect(planRows().map(m => m.planReview?.status)).toContain("draft");
    handleEngineEvents([reviewEvent({ revision: 2 })], deps());
    expect(planRows()).toHaveLength(2);
    expect(planRows().map(m => m.planReview?.status)).toContain("approved");
  });
}

describe("plan review history restore (first-page load)", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    void i18n.changeLanguage("zh");
    useChatStore.setState({
      openTabs: [],
      active: null,
      sessions: [],
      bySession: {},
      pendingPlanReviewsByKey: {},
      streamingByKey: {},
    });
  });

  historyOrdering();

  it("calls listPlanReviews and merges records after the page applies", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "user", text: "旧需求", ts: null }],
      nextBefore: null,
      subagentHistory: [],
    });
    // Deliberately newest-first: the merge must sort by revision regardless
    // of backend list ordering.
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([
      recordOf({ revision: 2, status: "awaiting_review", contentHash: "h2" }),
      recordOf({ revision: 1, status: "superseded", supersededBy: 2 }),
    ]);
    await act(async () => {
      await useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    });
    expect(vi.mocked(ipc.listPlanReviews)).toHaveBeenCalledWith("claude", "s-1");
    const messages = useChatStore.getState().bySession[KEY].messages;
    expect(messages.some((m) => m.role === "user")).toBe(true);
    const rows = planRows();
    expect(rows).toHaveLength(2);
    expect(rows[0].planReview?.revision).toBe(1);
    expect(rows[0].planReview?.status).toBe("superseded");
    expect(rows[1].planReview?.revision).toBe(2);
    expect(rows[1].planReview?.status).toBe("awaiting_review");
  });

  it("late live events update the restored row instead of duplicating it", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "user", text: "旧需求", ts: null }],
      nextBefore: null,
      subagentHistory: [],
    });
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([recordOf()]);
    await act(async () => {
      await useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    });
    handleEngineEvents(
      [reviewEvent({ content: "# 计划 v1.1", contentHash: "h1b" }), settledEvent("p-1", 1, "approved")],
      deps(),
    );
    const rows = planRows();
    expect(rows).toHaveLength(1);
    expect(rows[0].planReview?.content).toBe("# 计划 v1.1");
    expect(rows[0].planReview?.status).toBe("approved");
  });

  it("a listPlanReviews failure never blocks the session load", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "user", text: "旧需求", ts: null }],
      nextBefore: null,
      subagentHistory: [],
    });
    vi.mocked(ipc.listPlanReviews).mockRejectedValue(new Error("db gone"));
    await act(async () => {
      await useChatStore.getState().selectSession("claude", "s-1", "/tmp/ws");
    });
    const session = useChatStore.getState().bySession[KEY];
    expect(session.messages.some((m) => m.role === "user")).toBe(true);
    expect(session.error).toBeNull();
    expect(session.loading).toBe(false);
    expect(planRows()).toHaveLength(0);
  });
});
