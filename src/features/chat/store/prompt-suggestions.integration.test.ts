import { beforeEach, describe, expect, it, vi } from "vitest";
import { finishRunLifecycle, handleEngineEvents, settledRuns } from "./engine-events";
import { beginPromptSuggestionTurn, observePromptSuggestion, getPromptSuggestion, resetPromptSuggestions, setPromptSuggestionsEnabled } from "../prompt-suggestions";
import type { EngineEventPayload } from "@/lib/events";
vi.mock("@/lib/ipc", () => ({ ipc: {} }));

describe("预测旁路与聊天终态隔离", () => {
  beforeEach(() => { resetPromptSuggestions(); setPromptSuggestionsEnabled(true); settledRuns.clear(); });
  it.each(["cancelled", "failed"] as const)("%s 收敛使建议失效，晚到完成和预测不能恢复", (status) => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    finishRunLifecycle("r1", status);
    observePromptSuggestion("claude/s1", done);
    const deps = { set: vi.fn(), get: vi.fn(), drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents([{ ...done, kind: "prompt_suggestion", seq: 2, data: { text: "不能复活的建议" } }], deps as never);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    expect(deps.set).not.toHaveBeenCalled();
    expect(deps.get).not.toHaveBeenCalled();
  });
  it.each(["cancelled", "failed"] as const)("%s 收敛同时清除已经显示的建议", (status) => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    observePromptSuggestion("claude/s1", done);
    const prediction: EngineEventPayload = { ...done, kind: "prompt_suggestion", data: { text: "已有建议" } };
    observePromptSuggestion("claude/s1", prediction);
    expect(getPromptSuggestion("claude/s1")).toBe("已有建议");
    finishRunLifecycle("r1", status);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    observePromptSuggestion("claude/s1", done);
    observePromptSuggestion("claude/s1", prediction);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("旧回合取消不能清除新回合的建议", () => {
    beginPromptSuggestionTurn("claude/s1", "r1");
    beginPromptSuggestionTurn("claude/s1", "r2");
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r2", sessionId: "s1", seq: 1, data: {} };
    observePromptSuggestion("claude/s1", done);
    observePromptSuggestion("claude/s1", { ...done, kind: "prompt_suggestion", data: { text: "新回合的建议" } });
    finishRunLifecycle("r1", "cancelled");
    expect(getPromptSuggestion("claude/s1")).toBe("新回合的建议");
  });
  it("Done 后仍接收预测，但不修改消息、流式状态或触发队列", () => {
    const done: EngineEventPayload = { kind: "done", engine: "claude", runId: "r1", sessionId: "s1", seq: 1, data: {} };
    beginPromptSuggestionTurn("claude/s1", "r1");
    observePromptSuggestion("claude/s1", done);
    const terminal = { kind: "done" as const, evictedKey: "claude/s1" };
    settledRuns.set("r1", terminal);
    const deps = { set: vi.fn(), get: vi.fn(), drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn() };
    handleEngineEvents([{ ...done, kind: "prompt_suggestion", seq: 2, data: { text: "继续运行测试" } }], deps as never);
    expect(getPromptSuggestion("claude/s1")).toBe("继续运行测试");
    expect(deps.set).not.toHaveBeenCalled();
    expect(deps.get).not.toHaveBeenCalled();
    expect(deps.drainQueue).not.toHaveBeenCalled();
    expect(settledRuns.get("r1")).toBe(terminal);
  });
});
