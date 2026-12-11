import { describe, expect, it } from "vitest";
import type { Message, PlanReview, SessionMeta } from "@/lib/ipc";
import { deriveActiveMonitorItems, selectActiveMonitorStatuses } from "./active-monitor";
import { updatePendingPlanReviews } from "./store/plan-review";
import { EMPTY_SESSION } from "./store/stream";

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

function question(status: NonNullable<Message["question"]>["status"]): Message {
  return {
    role: "question",
    text: "",
    seq: 1,
    ts: null,
    question: { requestId: "ask", runId: "run", questions: [], status },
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
    const request = question("pending");
    request.question!.permission = { toolName: "Edit" };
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
