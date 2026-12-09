import { describe, expect, it } from "vitest";
import { zh } from "@/i18n/zh";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { buildRows, collectToolKeys, rowKey } from "./timeline-rows";

describe("buildRows hidden agent status deliveries", () => {
  const delivery: Message = {
    seq: 2,
    role: AGENT_STATUS_ROLE,
    text: "Worker completed",
    ts: null,
    result: { details: { jobs: [{ jobId: "Worker", status: "completed" }] } },
  };

  it("does not render a hidden delivery on its own", () => {
    expect(buildRows([delivery])).toEqual([]);
  });

  it("keeps two tools separated by a hidden delivery in one process row", () => {
    const first: Message = { seq: 1, role: "tool", text: "read · First file", ts: null };
    const second: Message = { seq: 3, role: "tool", text: "edit · Second file", ts: null };

    const rows = buildRows([first, delivery, second]);

    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      kind: "process",
      firstSeq: 1,
      items: [
        { type: "tool", text: "read · First file" },
        { type: "tool", text: "edit · Second file" },
      ],
    });
    expect(rowKey(rows[0])).toBe("process-1");
    expect(collectToolKeys(rows)).toEqual(["1:0", "1:1"]);
  });

  it("skips leading and trailing deliveries without changing process identity", () => {
    const tool: Message = { seq: 3, role: "tool", text: "read", ts: null };
    const trailing: Message = { ...delivery, seq: 4 };
    const original = buildRows([tool]);

    const rows = buildRows([delivery, tool, trailing]);

    expect(rows).toHaveLength(1);
    expect(rows[0]).toBe(original[0]);
    expect(rows[0]).toMatchObject({ kind: "process", firstSeq: 3, items: [{ type: "tool", text: "read" }] });
  });

  it("keeps tools and thinking together across status, placeholder, and resume-nudge rows", () => {
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "read", ts: null },
      delivery,
      { seq: 3, role: "user", text: zh.chat.autoCompactResume, ts: null },
      { seq: 4, role: "assistant", text: "·", ts: null },
      { seq: 5, role: "thinking", text: "Inspecting the result", ts: null },
      { seq: 6, role: "tool", text: "edit", ts: null },
    ];

    const rows = buildRows(messages);

    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      kind: "process",
      firstSeq: 1,
      items: [
        { type: "tool", text: "read" },
        { type: "thinking", text: "Inspecting the result" },
        { type: "tool", text: "edit" },
      ],
    });
  });

  it("preserves visible assistant boundaries around hidden deliveries", () => {
    const first: Message = { seq: 1, role: "tool", text: "read", ts: null };
    const assistant: Message = { seq: 3, role: "assistant", text: "The file needs an edit.", ts: null };
    const second: Message = { seq: 4, role: "tool", text: "edit", ts: null };

    const rows = buildRows([first, delivery, assistant, second]);

    expect(rows).toHaveLength(3);
    expect(rows[0]).toMatchObject({ kind: "process", firstSeq: 1, items: [{ text: "read" }] });
    expect(rows[1]).toEqual({ kind: "msg", message: assistant, turnFinal: true });
    expect(rows[2]).toMatchObject({ kind: "process", firstSeq: 4, items: [{ text: "edit" }] });
  });

  it("does not let hidden deliveries consume assistant footer slots or create turn boundaries", () => {
    const first: Message = { seq: 1, role: "assistant", text: "First segment", ts: null };
    const final: Message = { seq: 3, role: "assistant", text: "Final segment", ts: null };

    expect(buildRows([first, delivery, final, { ...delivery, seq: 4 }])).toEqual([
      { kind: "msg", message: first, turnFinal: false },
      { kind: "msg", message: final, turnFinal: true },
    ]);
  });

  it("preserves visible compaction curtains between process groups", () => {
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "read", ts: null },
      delivery,
      { seq: 3, role: "user", text: "/compact", ts: null },
      { seq: 4, role: "tool", text: "edit", ts: null },
    ];

    const rows = buildRows(messages);

    expect(rows).toHaveLength(3);
    expect(rows[0]).toMatchObject({ kind: "process", firstSeq: 1 });
    expect(rows[1]).toEqual({ kind: "curtain", seq: 3 });
    expect(rows[2]).toMatchObject({ kind: "process", firstSeq: 4 });
  });
});

describe("buildRows completed Codex turns", () => {
  type AssistantPhase = "commentary" | "partial_answer" | "final_answer";
  type PhasedMessage = Message & { assistantPhase?: AssistantPhase };

  function message(seq: number, role: string, text: string, phase?: AssistantPhase): PhasedMessage {
    return { seq, role, text, ts: null, ...(phase ? { assistantPhase: phase } : {}) };
  }

  it("groups commentary, thinking and tools in order while keeping every final answer visible", () => {
    const rows = buildRows([
      message(1, "user", "修改项目"),
      message(2, "assistant", "先检查文件", "commentary"),
      message(3, "thinking", "分析依赖"),
      message(4, "tool", "read"),
      message(5, "assistant", "继续修复", "commentary"),
      message(6, "tool", "edit"),
      message(7, "assistant", "第一段答复", "final_answer"),
      message(8, "assistant", "第二段答复", "final_answer"),
    ], { engine: "codex", streaming: false });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1, role: "user" } },
      { kind: "process", items: [
        { text: "先检查文件" }, { text: "分析依赖" }, { text: "read" },
        { text: "继续修复" }, { text: "edit" },
      ] },
      { kind: "msg", message: { seq: 7, text: "第一段答复" } },
      { kind: "msg", message: { seq: 8, text: "第二段答复" } },
    ]);
  });

  it("keeps the process key when earlier commentary joins at turn end", () => {
    const messages = [
      message(1, "user", "修改项目"),
      message(2, "assistant", "先检查文件", "commentary"),
      message(3, "thinking", "分析依赖"),
      message(4, "tool", "read"),
    ];
    const liveProcess = buildRows(messages, { engine: "codex", streaming: true })
      .find((row) => row.kind === "process");
    const settledProcess = buildRows([
      ...messages,
      message(5, "assistant", "修改完成", "final_answer"),
    ], { engine: "codex", streaming: false }).find((row) => row.kind === "process");

    expect(liveProcess).toMatchObject({ kind: "process", firstSeq: 3 });
    expect(settledProcess).toMatchObject({
      kind: "process",
      firstSeq: 2,
      items: [{ text: "先检查文件" }, { text: "分析依赖" }, { text: "read" }],
    });
    expect(rowKey(settledProcess!)).toBe(rowKey(liveProcess!));
  });

  it("separates adjacent commentary and final answer even without tools", () => {
    const rows = buildRows([
      message(1, "user", "回答"),
      message(2, "assistant", "我来查看", "commentary"),
      message(3, "assistant", "这是答复", "final_answer"),
    ], { engine: "codex", streaming: false });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [{ text: "我来查看" }] },
      { kind: "msg", message: { seq: 3, text: "这是答复" } },
    ]);
  });

  it("keeps a partial answer visible even when tools and a final answer follow", () => {
    const rows = buildRows([
      message(1, "user", "分析"),
      message(2, "assistant", "先读取", "commentary"),
      message(3, "tool", "read"),
      message(4, "assistant", "阶段性答复", "partial_answer"),
      message(5, "assistant", "再验证", "commentary"),
      message(6, "tool", "check"),
      message(7, "assistant", "最终答复", "final_answer"),
    ], { engine: "codex", streaming: false });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [{ text: "先读取" }, { text: "read" }] },
      { kind: "msg", message: { seq: 4, text: "阶段性答复" } },
      { kind: "process", items: [{ text: "再验证" }, { text: "check" }] },
      { kind: "msg", message: { seq: 7, text: "最终答复" } },
    ]);
  });

  it("keeps all assistant segments after the last tool when phases are absent", () => {
    const rows = buildRows([
      message(1, "user", "分析"),
      message(2, "assistant", "先检查"),
      message(3, "thinking", "分析中"),
      message(4, "tool", "read"),
      message(5, "assistant", "继续修改"),
      message(6, "tool", "edit"),
      message(7, "assistant", "第一段答复"),
      message(8, "assistant", "第二段答复"),
    ], { engine: "codex", streaming: false });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [
        { text: "先检查" }, { text: "分析中" }, { text: "read" },
        { text: "继续修改" }, { text: "edit" },
      ] },
      { kind: "msg", message: { seq: 7, text: "第一段答复" } },
      { kind: "msg", message: { seq: 8, text: "第二段答复" } },
    ]);
  });

  it("retains the last visible assistant message when the turn stops without a final answer", () => {
    const rows = buildRows([
      message(1, "user", "处理"),
      message(2, "assistant", "开始检查", "commentary"),
      message(3, "tool", "read"),
      message(4, "assistant", "即将执行", "commentary"),
      message(5, "tool", "edit"),
    ], { engine: "codex", streaming: false });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [{ text: "开始检查" }, { text: "read" }] },
      { kind: "msg", message: { seq: 4, text: "即将执行" } },
      { kind: "process", items: [{ text: "edit" }] },
    ]);
  });

  it.each([false, true])("keeps the last commentary after a partial answer when no final answer arrives (new turn: %s)", (newTurnStarted) => {
    const messages = [
      message(1, "user", "处理"),
      message(2, "assistant", "开始检查", "commentary"),
      message(3, "tool", "read"),
      message(4, "assistant", "阶段性答复", "partial_answer"),
      message(5, "assistant", "继续检查", "commentary"),
      message(6, "tool", "check"),
      message(7, "assistant", "检查中断，稍后继续", "commentary"),
    ];
    if (newTurnStarted) messages.push(message(8, "user", "继续处理"));

    expect(buildRows(messages, { engine: "codex", streaming: newTurnStarted })).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [{ text: "开始检查" }, { text: "read" }] },
      { kind: "msg", message: { seq: 4, text: "阶段性答复" } },
      { kind: "process", items: [{ text: "继续检查" }, { text: "check" }] },
      { kind: "msg", message: { seq: 7, text: "检查中断，稍后继续" } },
      ...(newTurnStarted ? [{ kind: "msg", message: { seq: 8 } }] : []),
    ]);
  });

  it("groups completed history while leaving the current streaming turn unchanged", () => {
    const rows = buildRows([
      message(1, "user", "上一轮"),
      message(2, "assistant", "旧说明", "commentary"),
      message(3, "tool", "read"),
      message(4, "assistant", "旧答复", "final_answer"),
      message(5, "user", "当前轮"),
      message(6, "assistant", "当前说明", "commentary"),
      message(7, "tool", "edit"),
    ], { engine: "codex", streaming: true });

    expect(rows).toMatchObject([
      { kind: "msg", message: { seq: 1 } },
      { kind: "process", items: [{ text: "旧说明" }, { text: "read" }] },
      { kind: "msg", message: { seq: 4, text: "旧答复" } },
      { kind: "msg", message: { seq: 5 } },
      { kind: "msg", message: { seq: 6, text: "当前说明" } },
      { kind: "process", items: [{ text: "edit" }] },
    ]);
  });

  it.each(["claude", "gemini", "qoder"])("leaves %s timeline grouping unchanged", (engine) => {
    const messages = [
      message(1, "user", "分析"),
      message(2, "assistant", "说明", "commentary"),
      message(3, "thinking", "思考"),
      message(4, "tool", "read"),
      message(5, "assistant", "答复", "final_answer"),
    ];

    expect(buildRows(messages, { engine, streaming: false })).toEqual(buildRows(messages));
  });
});
