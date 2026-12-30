import { describe, expect, it } from "vitest";
import type { Message, PlanReview, SessionMeta } from "@/lib/ipc";
import { deriveActiveMonitorItems, deriveCompletedMonitorItems, selectActiveMonitorStatuses } from "./active-monitor";
import { updatePendingPlanReviews } from "./store/plan-review";
import { appendToolMessages, bufferStreamPart, EMPTY_SESSION, flushPendingStreams } from "./store/stream";
import { pendingInteractions } from "./pending-interactions";

function session(sessionId: string, title: string, workspacePath = "/work/app"): SessionMeta {
  return {
    engine: "codex", sessionId, workspacePath, title, customTitle: null,
    filePath: "", fileSize: 0, fileMtimeMs: 0, preview: "", createdAt: null,
    updatedAt: null, messageCount: 0, pinned: false,
  };
}

function grant(status: NonNullable<Message["grant"]>["status"]): Message {
  return { role: "grant", text: "", seq: 1, ts: null, path: "/work/outside", grant: { status } };
}

function question(
  status: NonNullable<Message["question"]>["status"],
  fields: Partial<NonNullable<Message["question"]>> = {},
): Message {
  return {
    role: "question",
    text: "",
    seq: 1,
    ts: null,
    question: { requestId: "ask", runId: "run", questions: [], status, ...fields },
  };
}

function plan(status: PlanReview["status"]): PlanReview {
  return {
    planId: "plan", revision: 2, status,
    engine: "codex", sessionId: "plan", workspacePath: "/work/app", runId: null,
    title: "", content: "", contentHash: "", complete: true, reviewKind: "next_turn",
    nativePlanId: null, execPermission: "", execution: "not_started",
    decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
  };
}

describe("active monitor rows", () => {
  it("keeps pending approvals across tool batches but rereads a replaced interaction", () => {
    let reads = 0;
    const historic = { ...grant("pending"), get role() { reads++; return "grant"; } };
    const ask = { ...question("pending"), seq: 2 };
    const key = "codex/tools";
    const session = { ...EMPTY_SESSION, messages: [historic, ask] as Message[] };
    let state = { bySession: { [key]: session } };
    const set = (update: (s: typeof state) => Partial<typeof state>) => { state = { ...state, ...update(state) }; };
    const interaction = () => pendingInteractions(state.bySession[key].messages);
    const initial = interaction();
    // The first patch must index seqs and roles once. Subsequent receipts
    // must not rescan that prefix to refresh the approval state.
    const first = { text: "Read", toolCallId: "first" };
    appendToolMessages(set, key, [first, { ...first, patch: true, result: "ok" }], null);
    expect(interaction()).toBe(initial);
    reads = 0;
    const call = { text: "Read", toolCallId: "t" };
    bufferStreamPart(key, "delta", "字🙂", null);
    appendToolMessages(set, key, [call], null);
    expect(interaction()).toBe(initial);
    appendToolMessages(set, key, [{ ...call, patch: true, result: "ok" }], null);
    expect(interaction()).toBe(initial);
    expect(reads).toBe(0);

    // Legacy histories can have tied sequence numbers. An argument patch
    // also rewrites the question in that case, so the cached row is stale.
    const tool: Message = { ...call, role: "tool", ts: null, seq: ask.seq };
    state.bySession[key] = { ...session, messages: [ask, tool] };
    expect(interaction().question?.message).toBe(ask);
    appendToolMessages(set, key, [{ ...call, patch: true, args: { file: "a" } }], null);
    expect(interaction().question?.message).not.toBe(ask);
    expect(interaction().question?.message).toBe(state.bySession[key].messages[0]);
  });

  it("keeps approvals across text-only flushes without rereading history, then sees cancellation", () => {
    let reads = 0;
    const old = { ...grant("pending"), get role() { reads++; return "grant"; } };
    const ask = question("pending");
    const messages = [old, ask];
    const key = "codex/stream";
    let state = {
      bySession: { [key]: { ...EMPTY_SESSION, messages, streaming: true } },
      streamingByKey: {}, pendingPlanReviewsByKey: {},
    };
    const flush = () => {
      bufferStreamPart(key, "thinking", "想", null);
      bufferStreamPart(key, "delta", "你好🚀", null);
      flushPendingStreams<typeof state>(update => { state = { ...state, ...update(state) }; });
      return state.bySession[key].messages;
    };
    const before = pendingInteractions(messages);
    reads = 0;
    for (let i = 0; i < 3; i++) {
      const next = flush();
      expect(selectActiveMonitorStatuses(state)[key]).toBe("question");
      expect(pendingInteractions(next)).toEqual(before);
      expect(pendingInteractions(next).question?.message).toBe(ask);
    }
    expect(reads).toBe(0);
    expect(messages).toHaveLength(2);
    state.bySession[key] = { ...state.bySession[key], messages: [old, question("cancelled")] };
    expect(selectActiveMonitorStatuses(state)[key]).toBe("permission");
    state.bySession[key] = { ...state.bySession[key], messages: [grant("granted")] };
    expect(pendingInteractions(flush())).toEqual({ question: null, hasDirectoryGrant: false });
    expect(selectActiveMonitorStatuses(state)[key]).toBe("running");
  });

  it("looks up active metadata without rereading idle titles and respects a refreshed catalog", () => {
    let reads = 0;
    const idle = { ...session("idle", ""), get title() { reads++; return "Hidden"; } };
    const owner = session("shared", "First");
    const metadata = { sessions: [idle, owner], openTabs: [], pendingPlanReviewsByKey: {}, retryingByKey: {} };
    const statuses = { "codex/shared": "running" } as const;
    expect(deriveActiveMonitorItems(metadata, statuses)[0].title).toBe("First");
    expect(deriveActiveMonitorItems(metadata, statuses)[0].title).toBe("First");
    expect(reads).toBe(0);
    const sessions = [owner, { ...owner, customTitle: "Last" }];
    expect(deriveActiveMonitorItems({ ...metadata, sessions }, statuses)[0].title).toBe("Last");
  });

  it("omits idle sessions and resolved actions", () => {
    const statuses = selectActiveMonitorStatuses({
      bySession: {
        "codex/idle": {
          ...EMPTY_SESSION,
          messages: [grant("declined"), grant("granted"), question("answered"), question("cancelled")],
        },
      },
      pendingPlanReviewsByKey: updatePendingPlanReviews({}, "codex/idle", [plan("approved")], null),
      streamingByKey: {},
    });
    expect(statuses).toEqual({});
    expect(deriveActiveMonitorItems({
      sessions: [session("idle", "Idle")], openTabs: [], pendingPlanReviewsByKey: {}, retryingByKey: {},
    }, statuses)).toEqual([]);
  });

  it("keeps catalog order for different keys with identical localized sort weights", () => {
    const sessions = [session("é", "Same"), session("e\u0301", "Same")];
    const keys = sessions.map(s => `codex/${s.sessionId}`);
    const rows = deriveActiveMonitorItems({
      sessions, openTabs: [], pendingPlanReviewsByKey: {}, retryingByKey: {},
    }, { [keys[1]]: "running", [keys[0]]: "running" });
    expect(rows.map(row => row.key)).toEqual(keys);
  });

  it("puts awaiting permissions, questions and plans above running sessions across workspaces", () => {
    const needingGrant = {
      ...session("grant", "Original title", "D:\\work\\tools\\"),
      customTitle: "Zulu",
    };
    const needingQuestion = session("ask", "Beta", "/work/interface");
    const needingPlan = session("plan", "Beta", "/work/analysis");
    const running = session("runner", "Aardvark");
    const streaming = session("streamer", "Alpine");
    const statuses = selectActiveMonitorStatuses({
      bySession: {
        "codex/grant": { ...EMPTY_SESSION, messages: [grant("pending")] },
        "codex/ask": { ...EMPTY_SESSION, streaming: true, messages: [question("pending")] },
        "codex/streamer": { ...EMPTY_SESSION, streaming: true },
      },
      pendingPlanReviewsByKey: { "codex/plan": [plan("awaiting_review")] },
      streamingByKey: { "codex/runner": true, "codex/grant": true },
    });
    const items = deriveActiveMonitorItems({
      sessions: [running, needingPlan, needingGrant, needingQuestion, streaming],
      openTabs: [{
        engine: needingGrant.engine,
        sessionId: needingGrant.sessionId,
        workspacePath: needingGrant.workspacePath,
      }],
      pendingPlanReviewsByKey: {},
      retryingByKey: { "codex/runner": true },
    }, statuses);
    expect(items.map(({ key, status }) => [key, status])).toEqual([
      ["codex/ask", "question"],
      ["codex/plan", "plan"],
      ["codex/grant", "permission"],
      ["codex/runner", "running"],
      ["codex/streamer", "running"],
    ]);
    expect(items[2]).toMatchObject({ workspaceName: "tools", title: "Zulu" });
    expect(items[3].retrying).toBe(true);
  });

  it("matches the plan dock when a deferred review is reopened or submitted", () => {
    const key = "codex/plan";
    let pendingPlanReviewsByKey = {};
    function status(record: PlanReview, resume: string | null = null) {
      pendingPlanReviewsByKey = updatePendingPlanReviews(pendingPlanReviewsByKey, key, [record], resume);
      return selectActiveMonitorStatuses({ bySession: {}, pendingPlanReviewsByKey, streamingByKey: {} })[key];
    }

    const deferred = plan("deferred");
    expect(status(deferred)).toBeUndefined();
    expect(status(deferred, "plan:1")).toBeUndefined();
    expect(status(deferred, "plan:2")).toBe("plan");
    expect(status(plan("submitting"))).toBe("plan");
    expect(status(deferred)).toBeUndefined();
  });

  it("labels interactive permission prompts as approvals and prioritizes the plan dock", () => {
    const request = question("pending", { permission: { toolName: "Edit" } });
    const messages = [grant("pending"), question("pending"), request];
    expect(selectActiveMonitorStatuses({
      bySession: {
        "codex/permission": { ...EMPTY_SESSION, messages },
        "codex/plan": { ...EMPTY_SESSION, messages },
      },
      pendingPlanReviewsByKey: { "codex/plan": [plan("awaiting_review")] },
      streamingByKey: {},
    })).toEqual({ "codex/permission": "permission", "codex/plan": "plan" });
  });

  it.each([
    { engine: "claude", runId: "current", both: "permission" },
    { engine: "claude", runId: "previous", both: "question" },
    { engine: "omp", runId: "previous", both: "question" },
  ])("isolates $engine approvals from the $runId turn across partial settlements", ({ engine, runId, both }) => {
    const owner = { ...session("shared", "Owner"), engine };
    const tab = { engine, sessionId: owner.sessionId, workspacePath: owner.workspacePath };
    const other = session("shared", "Other", "/work/other");
    const key = `${engine}/shared`;
    const review = { ...plan("awaiting_review"), engine, sessionId: owner.sessionId };
    // Every subset still pending after three independent callbacks. The two
    // request IDs can repeat across turns, but not within one turn.
    const subsets = [
      ["cancelled", "answered", "declined", undefined],
      ["cancelled", "answered", "pending", "permission"],
      ["cancelled", "pending", "declined", "question"],
      ["cancelled", "pending", "pending", "question"],
      ["pending", "answered", "declined", "permission"],
      ["pending", "answered", "pending", "permission"],
      ["pending", "pending", "declined", both],
      ["pending", "pending", "pending", both],
    ] as const;
    for (const [permission, asking, directory, expected] of subsets) {
      const messages = [
        grant(directory),
        question(permission, {
          runId, requestId: runId === "current" ? "approve" : "ask",
          ...(engine === "omp" ? { kind: "permission" } : { permission: { toolName: "Edit" } }),
        }),
        question(asking, { runId: "current" }),
        { ...grant("pending"), path: undefined }, // informational only
      ].map((message, index) => ({ ...message, seq: index + 1 }));

      // Toggle plan and stream independently without replacing the history.
      for (const running of [false, true]) {
        for (const reviewing of [false, true]) {
          const pendingPlanReviewsByKey = reviewing ? { [key]: [review] } : {};
          const statuses = selectActiveMonitorStatuses({
            bySession: {
              [key]: { ...EMPTY_SESSION, messages, streaming: running },
              "codex/shared": { ...EMPTY_SESSION, messages: [grant("pending")], historyEvicted: true },
            },
            pendingPlanReviewsByKey, streamingByKey: {},
          });
          const rows = deriveActiveMonitorItems({
            sessions: [owner, other], openTabs: [tab], pendingPlanReviewsByKey, retryingByKey: {},
          }, statuses);
          const status = reviewing ? "plan" : expected ?? (running ? "running" : undefined);
          const label = JSON.stringify({ permission, asking, directory, running, reviewing });
          expect(rows.filter((row) => row.key === key).map((row) => row.status), label)
            .toEqual(status ? [status] : []);
          expect(rows.find((row) => row.key === "codex/shared"), label).toMatchObject({
            title: "Other", workspacePath: other.workspacePath, status: "permission",
          });
        }
      }
    }
  });

  it("can address first turns before metadata arrives or after the draft tab is closed", () => {
    const workspacePath = "D:\\work\\new-project";
    const draftKey = `new:claude:${workspacePath}`;
    const items = deriveActiveMonitorItems({
      sessions: [],
      openTabs: [{ engine: "codex", sessionId: "native", workspacePath: "/work/other" }],
      pendingPlanReviewsByKey: {},
      retryingByKey: {},
    }, { [draftKey]: "question", "codex/native": "running" });
    expect(items).toMatchObject([
      { key: draftKey, engine: "claude", workspaceName: "new-project", title: "" },
      { key: "codex/native", engine: "codex", workspaceName: "other", title: "" },
    ]);
  });
});

describe("completed monitor rows", () => {
  it("lists only unseen sessions that are not back in an active status, newest first", () => {
    const older = { ...session("older", "Older", "D:\\work\\alpha"), updatedAt: 100 };
    const newer = { ...session("newer", "Newer", "/work/beta"), customTitle: "Custom newer", updatedAt: 200 };
    const read = { ...session("read", "Read"), updatedAt: 300 };
    const running = { ...session("running", "Running"), updatedAt: 400 };
    const items = deriveCompletedMonitorItems(
      {
        sessions: [older, read, newer, running],
        unseen: { "codex/older": true, "codex/newer": true, "codex/running": true },
      },
      { "codex/running": "running" },
      "Untitled",
    );
    expect(items).toEqual([
      { key: "codex/newer", engine: "codex", title: "Custom newer", workspacePath: "/work/beta", workspaceName: "beta", failed: false },
      { key: "codex/older", engine: "codex", title: "Older", workspacePath: "D:\\work\\alpha", workspaceName: "alpha", failed: false },
    ]);
  });

  it("falls back to untitled and returns an empty list once every session is read or active", () => {
    const untitled = session("untitled", "  ");
    expect(deriveCompletedMonitorItems({ sessions: [untitled], unseen: { "codex/untitled": true } }, {}, "未命名会话"))
      .toMatchObject([{ title: "未命名会话" }]);
    expect(deriveCompletedMonitorItems({ sessions: [untitled], unseen: {} })).toEqual([]);
    expect(deriveCompletedMonitorItems(
      { sessions: [untitled], unseen: { "codex/untitled": true } },
      { "codex/untitled": "question" },
    )).toEqual([]);
  });

  it("hides sessions in archived workspaces and deduplicates colliding session keys", () => {
    const archived = { ...session("arch", "Archived chat", "/work/old"), updatedAt: 500 };
    const dupA = { ...session("same", "Same", "/work/a"), updatedAt: 200 };
    const dupB = { ...session("same", "Same duplicate", "/work/b"), updatedAt: 300 };
    const claudeSame = { ...session("same", "Same", "/work/a"), engine: "claude", updatedAt: 200 };
    const items = deriveCompletedMonitorItems({
      sessions: [archived, dupA, dupB, claudeSame],
      unseen: { "codex/arch": true, "codex/same": true, "claude/same": true },
      workspaces: [
        { id: "w-old", path: "/work/old", name: "old", lastOpenedAt: null, sortOrder: 0, groupId: null },
        { id: "w-a", path: "/work/a", name: "a", lastOpenedAt: null, sortOrder: 1, groupId: null },
      ],
      archivedWorkspaces: ["w-old"],
    });
    expect(items.map((item) => item.key)).toEqual(["claude/same", "codex/same"]);
    expect(items[1]?.title).toBe("Same");
  });

  it("surfaces failed unseen sessions, unindexed formal tabs, and excludes removed workspaces", () => {
    const failed = { ...session("fail", "Failed run", "/work/a"), updatedAt: 200 };
    const removed = { ...session("gone", "Gone run", "/work/removed"), updatedAt: 300 };
    const items = deriveCompletedMonitorItems({
      sessions: [failed, removed],
      openTabs: [
        { engine: "claude", sessionId: "unindexed", workspacePath: "/work/a" },
        { engine: "claude", sessionId: null, workspacePath: "/work/a" },
      ],
      unseen: {
        "codex/fail": true,
        "codex/gone": true,
        "claude/unindexed": true,
        "new:claude:/work/a": true,
      },
      unseenErrors: { "codex/fail": true },
      workspaces: [
        { id: "w-a", path: "/work/a", name: "a", lastOpenedAt: null, sortOrder: 0, groupId: null },
      ],
      initialized: true,
    }, {}, "Untitled");

    expect(items).toEqual([
      { key: "codex/fail", engine: "codex", title: "Failed run", workspacePath: "/work/a", workspaceName: "a", failed: true },
      { key: "claude/unindexed", engine: "claude", title: "Untitled", workspacePath: "/work/a", workspaceName: "a", failed: false },
    ]);
  });
});
