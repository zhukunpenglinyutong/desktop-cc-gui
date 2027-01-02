import * as fc from "fast-check";
import { describe, expect, it } from "vitest";
import { zh } from "@/i18n/zh";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";
import { answeredRunSeqs, buildRows, collectToolKeys, createTimelineRowsBuilder, rowKey } from "./timeline-rows";

describe("incremental timeline rows", () => {
  const prompt: Message = { seq: 1, role: "user", text: "继续", ts: null };
  const answer: Message = { seq: 2, role: "assistant", text: "回答", ts: null };
  const tool: Message = { seq: 3, role: "tool", text: "Read", ts: null };

  it.each([true, false])("preserves the unchanged process after a thinking update (first = %s)", thinkingFirst => {
    const build = createTimelineRowsBuilder();
    const thinking = { ...tool, seq: thinkingFirst ? 4 : 5, role: "thinking", text: "思考" };
    const reply = { ...answer, seq: thinkingFirst ? 5 : 4 };
    const pair = (thought: Message, text: Message) =>
      thinkingFirst ? [tool, thought, text] : [tool, text, thought];
    build(pair(thinking, reply));
    const finalThought = { ...thinking, text: "思考完毕" };
    const settled = build(pair(finalThought, reply));
    const next = build(pair(finalThought, { ...reply, text: "回答中" }));
    const index = thinkingFirst ? 0 : 2;
    expect(next.layout).toBe(settled.layout);
    expect(next.rows[index]).toBe(settled.rows[index]);
  });

  it("matches a fresh fold when either live channel grows or both change in one flush", () => {
    const entry = fc.record({
      role: fc.constantFrom("user", "assistant", "tool", "thinking", "grant", AGENT_STATUS_ROLE, COMPACT_SUMMARY_ROLE),
      text: fc.constantFrom("继续", "回答🙂", "·", "/compact", zh.chat.autoCompactResume, ""),
    });
    fc.assert(fc.property(
      fc.array(entry, { maxLength: 24 }), fc.boolean(), fc.constantFrom("正文", "思考", "两者"),
      (history, thinkingFirst, channel) => {
        const prefix = history.map((m, i) => ({ ...m, seq: i + 1, ts: null }));
        const roles = thinkingFirst ? ["thinking", "assistant"] : ["assistant", "thinking"];
        const live = roles.map((role, i) => ({
          role, seq: prefix.length + i + 1, text: "开始", ts: null, live: true,
        }));
        const build = createTimelineRowsBuilder();
        const original = [...prefix, ...live];
        const initial = build(original);
        const updated = [...prefix, ...live.map(m => {
          if (channel === "正文" && m.role === "thinking" || channel === "思考" && m.role === "assistant") return m;
          return { ...m, text: m.text + "中文🙂" };
        })];
        const next = build(updated);
        expect(next.layout).toBe(initial.layout);
        expect(next.rows).toEqual(buildRows(updated));
        const settled = updated.map(m => "live" in m ? { ...m, live: false } : m);
        expect(build(settled).rows).toEqual(buildRows(settled));
        expect(initial.rows).toEqual(buildRows(original));
        expect(next.rows).toEqual(buildRows(updated));
      },
    ), { seed: 20261211, numRuns: 200 });
  });

  it("rebuilds across placeholder transitions, middle edits, metadata changes and pagination", () => {
    const build = createTimelineRowsBuilder();
    const hidden = { ...answer, seq: 4, text: "·" };
    const visible = { ...hidden, text: "🙂" };
    const changed = { ...answer, text: "改过的内容" };
    const model = { ...visible, model: "new-model", effort: "high" };
    let previous = build([prompt, answer, tool, hidden]);
    for (const messages of [
      [prompt, answer, tool, visible],
      [prompt, changed, tool, visible],
      [prompt, changed, tool, model],
      [{ ...prompt, seq: 0 }, prompt, changed, tool, model],
      [prompt, answer, tool, visible],
      [prompt, answer, tool, hidden],
      [],
    ]) {
      const next = build(messages);
      expect(next.layout).not.toBe(previous.layout);
      expect(next.rows).toEqual(buildRows(messages));
      previous = next;
    }
  });

  it("preserves the Codex layout during live citation updates and folds commentary on completion", () => {
    const build = createTimelineRowsBuilder();
    const commentary = { ...answer, assistantPhase: "commentary" };
    const final = { ...answer, seq: 3, assistantPhase: "final_answer", live: true };
    const options = { engine: "codex", streaming: true };
    const initial = build([prompt, commentary, final], options);
    const withCitation = {
      ...final,
      text: `${final.text}\n\n<oai-mem-citation>`,
      memoryCitation: { entries: [{ path: "MEMORY.md", lineStart: 1, lineEnd: 2, note: "test" }], threadIds: [] },
    };
    const updated = build([prompt, commentary, withCitation], options);
    expect(updated.layout).toBe(initial.layout);
    expect(updated.rows).toEqual(buildRows([prompt, commentary, withCitation], options));
    expect(updated.rows.at(-1)).toMatchObject({ displayText: `${final.text}\n\n`, citation: { entries: ["MEMORY.md:1-2|note=[test]"] } });

    const completed = build([prompt, commentary, { ...withCitation, text: final.text, live: false }], { ...options, streaming: false });
    expect(completed.layout).not.toBe(initial.layout);
    expect(completed.rows.map((row) => row.kind)).toEqual(["msg", "process", "msg"]);
  });
});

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

  it("keeps one turn end when a compaction summary splits a continued reply", () => {
    // What pi writes when it auto-compacts mid-turn and then answers: the
    // summary is a record inside one turn, not a turn boundary.
    const messages: Message[] = [
      { seq: 1, role: "user", text: "检查一下那个文件", ts: null },
      { seq: 2, role: "assistant", text: "正在检查。", ts: null },
      { seq: 3, role: "tool", text: "read · a.ts", ts: null },
      { seq: 4, role: COMPACT_SUMMARY_ROLE, text: "## 目标", ts: null },
      { seq: 5, role: "assistant", text: "结果是这样。", ts: null },
    ];

    const rows = buildRows(messages);

    // The grey line stays where the compaction happened...
    expect(rows[3]).toEqual({ kind: "curtain", seq: 4, done: true });
    // ...but it does not reopen the turn: only the last segment of the reply
    // carries the footer and the fork entry, exactly one per turn.
    expect(rows[1]).toEqual({ kind: "msg", message: messages[1], turnFinal: false });
    expect(rows[4]).toEqual({ kind: "msg", message: messages[4], turnFinal: true });
    expect(rows.filter((row) => row.kind === "msg" && row.turnFinal)).toHaveLength(1);
  });

  it("preserves the marker's position without proof of the same request", () => {
    const command: Message = { seq: 1, role: "user", text: "/compact", ts: null };
    const marker: Message = { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "", ts: null };
    const separate = [{ kind: "curtain", seq: 1 }, { kind: "curtain", seq: 3, done: true }];
    expect(buildRows([command, marker])).toEqual(separate);
    expect(buildRows([command, { ...marker, compactCommandSeq: 2 }])).toEqual(separate);
    const paired = { ...marker, compactCommandSeq: 1 };
    for (const hidden of [
      { role: "user", text: zh.chat.autoCompactResume },
      { role: "assistant", text: "·" },
      { role: AGENT_STATUS_ROLE, text: "" },
    ]) {
      expect(buildRows([command, { ...hidden, seq: 2, ts: null }, paired])).toEqual(separate);
    }
    // Loading an older page must not remove the only completion or duplicate it.
    const build = createTimelineRowsBuilder();
    expect(build([paired]).rows).toEqual([separate[1]]);
    expect(build([command, paired]).rows).toEqual([{ kind: "curtain", seq: 1, done: true }]);
    expect(build([command, paired, { ...marker, seq: 4 }]).rows).toEqual([
      { kind: "curtain", seq: 1, done: true }, { kind: "curtain", seq: 4, done: true },
    ]);
  });

  it("turns a reloaded compaction summary into the finished curtain line", () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "读一下那个文件", ts: null },
      {
        seq: 2,
        role: COMPACT_SUMMARY_ROLE,
        text: "This session is being continued from a previous conversation that ran out of context.",
        ts: null,
      },
      { seq: 3, role: "assistant", text: "继续之前的任务。", ts: null },
    ];

    const rows = buildRows(messages);

    expect(rows).toHaveLength(3);
    // `done` picks the past-tense label: the compaction already finished.
    expect(rows[1]).toEqual({ kind: "curtain", seq: 2, done: true });
    // The reply after the summary keeps its footer slot: it is the last reply
    // of the (still open) request, since nothing follows it.
    expect(rows[2]).toEqual({ kind: "msg", message: messages[2], turnFinal: true });
    expect(rowKey(rows[1])).toBe("curtain-2");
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

  it.each([true, false])("combines repeated automatic compactions without hiding the last reply (final %s)", finished => {
    const history: Message[] = [message(1, "user", "核对结果")];
    const add = (role: string, text: string, phase?: AssistantPhase) =>
      history.push(message(history.length + 1, role, text, phase));
    for (const [i, count] of [58, 136, 123, 160, 228, 107].entries()) {
      if (i) add(COMPACT_SUMMARY_ROLE, i === 3 ? "" : "摘要 " + i);
      add("assistant", "说明 " + i, "commentary");
      for (let j = 0; j < count; j++) add("tool", "Read");
    }
    add("assistant", "最新答复", finished ? "final_answer" : "commentary");
    if (!finished) for (let i = 0; i < 5; i++) add("tool", "Read");
    const rows = buildRows(history, { engine: "codex" });
    expect(rows.map(row => row.kind)).toEqual(["msg", "process", "msg", ...(!finished ? ["process"] : [])]);
    expect(rows[2]).toMatchObject({ turnFinal: true, message: { text: "最新答复" } });
    const group = rows[1];
    if (group.kind !== "process") throw Error("missing process");
    expect(group.items.map(item => item.seq)).toEqual(history.slice(1, -1 - (finished ? 0 : 5)).map(row => row.seq));
    expect(group.items.filter(item => item.type === "tool")).toHaveLength(812);
    expect(group.items.filter(item => item.type === "context_summary").map(item => item.text))
      .toEqual(["摘要 1", "摘要 2", "", "摘要 4", "摘要 5"]);
    if (!finished) expect(rows[3]).toMatchObject({ kind: "process", items: Array(5).fill({ type: "tool" }) });
  });

  it("preserves a standalone summary and explicit compaction commands between process groups", () => {
    const tool = message(1, "tool", "Read");
    const marker = message(3, COMPACT_SUMMARY_ROLE, "摘要");
    const next = message(4, "tool", "Search");
    const kinds = (messages: Message[], engine = "codex") => buildRows(messages, { engine }).map(row => row.kind);
    expect(kinds([tool, marker, next])).toEqual(["process"]);
    expect(kinds([tool, marker, next], "claude")).toEqual(["process", "curtain", "process"]);
    expect(kinds([tool, marker, next], "pi")).toEqual(["process", "curtain", "process"]);
    expect(kinds([tool, message(2, "user", "/compact"), { ...marker, compactCommandSeq: 2 }, next]))
      .toEqual(["process", "curtain", "process"]);
    expect(kinds([tool, { ...marker, compactCommandSeq: 2 }, next])).toEqual(["process", "curtain", "process"]);
    expect(kinds([tool, marker, { ...next, observedTurn: 2 }])).toEqual(["process", "curtain", "process"]);
    expect(kinds([tool, message(2, "user", zh.chat.autoCompactResume), marker, next]))
      .toEqual(["process", "curtain", "process"]);
    expect(kinds([marker, next])).toEqual(["curtain", "process"]);
    expect(kinds([tool, marker, message(4, "assistant", "结果", "final_answer")]))
      .toEqual(["process", "curtain", "msg"]);
  });

  it("keeps adjacent activity from other clients out of a compacted request", () => {
    const rows = buildRows([
      { ...message(1, "thinking", "之前的任务"), observedTurn: 1 },
      { ...message(2, "tool", "Read"), observedTurn: 2 },
      message(3, COMPACT_SUMMARY_ROLE, "第一份"),
      { ...message(4, COMPACT_SUMMARY_ROLE, "第二份"), observedTurn: 2 },
      { ...message(5, "thinking", "检查"), observedTurn: 2 },
      { ...message(6, "tool", "Search"), observedTurn: 3 },
    ], { engine: "codex" });
    expect(rows).toMatchObject([
      { kind: "process", firstSeq: 1, lastSeq: 1 },
      { kind: "process", firstSeq: 2, lastSeq: 5, items: [
        { type: "tool" }, { type: "context_summary" }, { type: "context_summary" }, { type: "thinking" },
      ] },
      { kind: "process", firstSeq: 6, lastSeq: 6 },
    ]);
  });

  it.each([1, 2])("uses the observed turn across a hidden resume prompt (turn %i)", turn => {
    const rows = buildRows([
      { ...message(1, "tool", "Read"), observedTurn: 1 }, message(2, "user", zh.chat.autoCompactResume),
      { ...message(3, "tool", "Search"), observedTurn: turn }, message(4, COMPACT_SUMMARY_ROLE, "摘要"),
      { ...message(5, "tool", "Read"), observedTurn: turn },
    ], { engine: "codex" });
    expect(rows).toMatchObject(turn === 1
      ? [{ kind: "process", firstSeq: 1, lastSeq: 5 }]
      : [{ kind: "process", firstSeq: 1, lastSeq: 1 }, { kind: "process", firstSeq: 3, lastSeq: 5 }]);
  });

  it("keeps adjacent automatic summaries and the original process key while fetching earlier messages", () => {
    const rows = buildRows([
      message(1, "assistant", "先读取", "commentary"), message(2, "tool", "Read"),
      message(3, COMPACT_SUMMARY_ROLE, "第一份"), message(4, COMPACT_SUMMARY_ROLE, "第二份"),
      message(5, "thinking", "检查"), message(6, "assistant", "结果", "final_answer"),
    ], { engine: "codex" });
    expect(rows.map(row => row.kind)).toEqual(["process", "msg"]);
    expect(rowKey(rows[0])).toBe("process-2");
    expect(rows[0]).toMatchObject({ firstSeq: 1, lastSeq: 5, items: [
      { type: "commentary" }, { type: "tool" }, { type: "context_summary", text: "第一份" },
      { type: "context_summary", text: "第二份" }, { type: "thinking" },
    ] });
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

/** 收尾与自动折叠用的是**同一套轮次判断**：原始消息里的 `user` 行开新请求
 *  （包括重载后不渲染的续接提示），压缩摘要只是轮次内的一条记录。 */
describe("turn model shared by the footer and the auto-fold", () => {
  const nudge = zh.chat.autoCompactResume;

  it("keeps Codex footers and citation statistics separate across a resume request and an observed turn", () => {
    const citation = { entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "来源" }], threadIds: [] };
    const messages: Message[] = [
      { seq: 1, role: "assistant", text: "前一轮", ts: null },
      { seq: 2, role: COMPACT_SUMMARY_ROLE, text: "摘要", ts: null },
      { seq: 3, role: "user", text: nudge, ts: null },
      { seq: 4, role: "assistant", text: "检查中", assistantPhase: "commentary", ts: null },
      { seq: 5, role: "tool", text: "read", ts: null },
      { seq: 6, role: "assistant", text: "已完成", assistantPhase: "final_answer", ts: null },
      { seq: 7, role: "assistant", text: "", memoryCitation: citation, usage: { output_tokens: 456 }, ts: null },
      { seq: 8, role: "assistant", text: "", memoryCitation: citation, usage: { output_tokens: 12 }, observedTurn: 1, ts: null },
    ];
    const rows = buildRows(messages, { engine: "codex" });
    expect(rows).toMatchObject([
      { kind: "msg", turnFinal: true, message: { seq: 1 } },
      { kind: "curtain", done: true },
      { kind: "process", items: [{ type: "commentary" }, { type: "tool" }] },
      { kind: "msg", turnFinal: true, message: { seq: 6 }, citationStats: { seq: 7 } },
      { kind: "msg", turnFinal: false, message: { seq: 7 } },
      { kind: "msg", turnFinal: false, message: { seq: 8 } },
    ]);
    expect(rows[0]).not.toHaveProperty("citationStats");
  });

  it("answers the run across a compaction summary inside one request", () => {
    // 第一轮：提问 → 工具 → 压缩摘要 → 回答。摘要把两者隔开，但仍是同一轮，
    // 所以这个工具组是「已有回答」：重挂时间线时不能重新展开。
    const messages: Message[] = [
      { seq: 1, role: "user", text: "看一下日志", ts: null },
      { seq: 2, role: "tool", text: "read · app.log", ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "", ts: null },
      { seq: 4, role: "assistant", text: "日志里是空指针。", ts: null },
    ];

    expect([...answeredRunSeqs(messages)]).toEqual([2]);
  });

  it("keeps the hidden resume nudge as a request boundary", () => {
    // 压缩后宿主补发续接提示（不渲染）再续答：那是新一次请求，上一轮的工具组
    // 不能被下一轮的回答算成「已有回答」，两个请求也各有一个收尾。
    const messages: Message[] = [
      { seq: 1, role: "user", text: "看一下日志", ts: null },
      { seq: 2, role: "tool", text: "read · app.log", ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "", ts: null },
      { seq: 4, role: "user", text: nudge, ts: null },
      { seq: 5, role: "assistant", text: "继续之前的问题。", ts: null },
    ];

    expect([...answeredRunSeqs(messages)]).toEqual([]);
  });

  it("gives each request its own turn end across a compaction and a nudge", () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "先看第一件事", ts: null },
      { seq: 2, role: "assistant", text: "第一件事做完了。", ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "", ts: null },
      { seq: 4, role: "user", text: nudge, ts: null },
      { seq: 5, role: "assistant", text: "接着做第二件事。", ts: null },
    ];

    const endings = buildRows(messages)
      .filter((row) => row.kind === "msg" && row.turnFinal)
      .map((row) => (row.kind === "msg" ? row.message.seq : 0));
    expect(endings).toEqual([2, 5]);
  });
});
