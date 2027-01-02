import { beforeEach, describe, expect, it } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import {
  abandonPendingPromptSuggestion,
  beginPromptSuggestionTurn, bindPromptSuggestionRun, dismissPromptSuggestion,
  getPromptSuggestion, observePromptSuggestion, resetPromptSuggestions,
  setPromptSuggestionsEnabled,
} from "./prompt-suggestions";

function event(kind: string, runId = "run-1", text: unknown = "继续修复并运行测试😀"): EngineEventPayload {
  return { kind: kind as EngineEventPayload["kind"], runId, engine: "claude", sessionId: "s1", seq: 1, data: { text } };
}

describe("原生下一句建议", () => {
  beforeEach(() => { resetPromptSuggestions(); setPromptSuggestionsEnabled(true); });

  it("完成后接受晚到的建议，不需要重开回合", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBe("继续修复并运行测试😀");
  });
  it("完成前的建议不展示，完成后才展示", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    observePromptSuggestion("claude/s1", event("done"));
    expect(getPromptSuggestion("claude/s1")).not.toBeNull();
  });
  it("新发送立即清除旧建议，并拒绝旧回合晚到的结果", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    beginPromptSuggestionTurn("claude/s1", "pending-2");
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    bindPromptSuggestionRun("pending-2", "run-2");
    observePromptSuggestion("claude/s1", event("done", "run-2"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-2", "检查结果"));
    expect(getPromptSuggestion("claude/s1")).toBe("检查结果");
  });
  it("同一回合的 launch 不重置用户编辑时忽略的建议", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    dismissPromptSuggestion("claude/s1");
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("绑定相同 run id 是幂等操作，不陷入 Map 迭代循环", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    bindPromptSuggestionRun("run-1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).not.toBeNull();
  });
  it("后台任务重开同一 run 时保留已忽略状态", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    dismissPromptSuggestion("claude/s1");
    beginPromptSuggestionTurn("claude/s1", "run-1", true);
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("重复恢复事件不会让已忽略建议重现", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    beginPromptSuggestionTurn("claude/s1", "run-1", true);
    dismissPromptSuggestion("claude/s1");
    beginPromptSuggestionTurn("claude/s1", "run-1", true);
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it.each(["turn_resumed 早于回执", "回执早于 turn_resumed"])(
    "%s 时保留本轮发送后用户已经忽略的建议",
    (order) => {
      beginPromptSuggestionTurn("claude/s1", "pending-send", false, true);
      dismissPromptSuggestion("claude/s1");
      if (order === "turn_resumed 早于回执") {
        beginPromptSuggestionTurn("claude/s1", "run-2", true);
        bindPromptSuggestionRun("pending-send", "run-2", "claude/s1");
      } else {
        bindPromptSuggestionRun("pending-send", "run-2", "claude/s1");
        beginPromptSuggestionTurn("claude/s1", "run-2", true);
      }
      observePromptSuggestion("claude/s1", event("done", "run-2"));
      observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-2", "不应重现"));
      expect(getPromptSuggestion("claude/s1")).toBeNull();
    },
  );

  it.each([true, false])("发送交接时旧后台回合自行恢复，回执仍绑定用户回合 (已忽略 %s)", (dismissed) => {
    const key = "claude/s1";
    beginPromptSuggestionTurn(key, "new", false, true);
    if (dismissed) dismissPromptSuggestion(key);
    beginPromptSuggestionTurn(key, "background", true);
    observePromptSuggestion(key, event("done", "background"));
    bindPromptSuggestionRun("new", "new", key);
    beginPromptSuggestionTurn(key, "new");
    observePromptSuggestion(key, event("done", "new"));
    observePromptSuggestion(key, event("prompt_suggestion", "new", "用户回合"));
    expect(getPromptSuggestion(key)).toBe(dismissed ? null : "用户回合");
  });

  it.each([[true, true], [true, false], [false, true], [false, false]])(
    "未缓存的旧回合先恢复再补发 launch，用户回合先启动 %s，已忽略 %s", (early, dismissed) => {
      const key = "claude/s1";
      beginPromptSuggestionTurn(key, "new", false, true);
      if (dismissed) dismissPromptSuggestion(key);
      beginPromptSuggestionTurn(key, "background", true);
      if (early) beginPromptSuggestionTurn(key, "new");
      bindPromptSuggestionRun("new", "new", key);
      beginPromptSuggestionTurn(key, "background");
      beginPromptSuggestionTurn(key, "new");
      observePromptSuggestion(key, event("done", "new"));
      observePromptSuggestion(key, event("prompt_suggestion", "new", "用户建议"));
      expect(getPromptSuggestion(key)).toBe(dismissed ? null : "用户建议");
      observePromptSuggestion(key, event("done", "background"));
      observePromptSuggestion(key, event("prompt_suggestion", "background", "旧回合"));
      expect(getPromptSuggestion(key)).toBe(dismissed ? null : "用户建议");
    },
  );

  it("等待回执的发送未忽略时，恢复回合仍正常显示建议", () => {
    beginPromptSuggestionTurn("claude/s1", "pending-send", false, true);
    beginPromptSuggestionTurn("claude/s1", "run-2", true);
    bindPromptSuggestionRun("pending-send", "run-2", "claude/s1");
    observePromptSuggestion("claude/s1", event("done", "run-2"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-2", "恢复建议"));
    expect(getPromptSuggestion("claude/s1")).toBe("恢复建议");
  });

  it("发送失败后清理等待回执的建议状态", () => {
    beginPromptSuggestionTurn("claude/s1", "pending-send", false, true);
    dismissPromptSuggestion("claude/s1");
    beginPromptSuggestionTurn("claude/s1", "run-2", true);
    abandonPendingPromptSuggestion("claude/s1");
    observePromptSuggestion("claude/s1", event("done", "run-2"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-2", "失败后不显示"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });

  it("真正的新回合使用新 runId，不继承上一回合的忽略状态", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    dismissPromptSuggestion("claude/s1");
    beginPromptSuggestionTurn("claude/s1", "run-2");
    observePromptSuggestion("claude/s1", event("done", "run-2"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-2", "新回合建议"));
    expect(getPromptSuggestion("claude/s1")).toBe("新回合建议");
  });
  it("首次发送从临时会话迁移到原生会话", () => {
    beginPromptSuggestionTurn("new:claude:/workspace", "pending");
    bindPromptSuggestionRun("pending", "run-1");
    observePromptSuggestion("claude/s1", event("session"));
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).not.toBeNull();
    expect(getPromptSuggestion("new:claude:/workspace")).toBeNull();
  });
  it("新会话已忽略后，同 runId 迁移到原生键的 launch 不重置忽略状态也不遗留旧键", () => {
    beginPromptSuggestionTurn("new:codex:/workspace", "pending");
    bindPromptSuggestionRun("pending", "run-1");
    dismissPromptSuggestion("new:codex:/workspace");
    beginPromptSuggestionTurn("codex/t1", "run-1");
    observePromptSuggestion("codex/t1", event("done"));
    observePromptSuggestion("codex/t1", event("prompt_suggestion"));
    expect(getPromptSuggestion("codex/t1")).toBeNull();
    expect(getPromptSuggestion("new:codex:/workspace")).toBeNull();
  });
  it("多行建议折叠为单行文本，防止撑高空输入框", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-1", "继续修复\r\n\n  并运行测试😀\u2028检查\u2029结果  "));
    expect(getPromptSuggestion("claude/s1")).toBe("继续修复 并运行测试😀 检查 结果");
  });
  it("key 缺失时按 runId 命中已有建议缓存", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion(undefined, event("prompt_suggestion", "run-1", "检查构建"));
    expect(getPromptSuggestion("claude/s1")).toBe("检查构建");
  });
  it("会话与引擎之间不会串建议", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s2")).toBeNull();
    expect(getPromptSuggestion("codex/s1")).toBeNull();
  });
  it("用户忽略后，重复消息不重新显示", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    dismissPromptSuggestion("claude/s1");
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("失败回合不显示建议，晚到完成不能复活它", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("error"));
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it("关闭设置立即清除建议，重新开启不恢复旧建议", () => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion"));
    setPromptSuggestionsEnabled(false);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
    setPromptSuggestionsEnabled(true);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
  it.each([null, 1, "", "   ", "x".repeat(1001), "bad\u0000text"])("拒绝非法建议 %s", (text) => {
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", event("done"));
    observePromptSuggestion("claude/s1", event("prompt_suggestion", "run-1", text));
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });
});
