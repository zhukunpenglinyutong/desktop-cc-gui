import * as fc from "fast-check";
import { describe, expect, it } from "vitest";
import { resolveForkAnchors, resolvePreviousTurnAnchor, resolvePreviousTurnAnchors } from "./MessageTimeline";
import { indexTurnAnchors, resolveForkAnchor } from "./turn-anchors";

import type { Message } from "@/lib/ipc";

const msg = (seq: number, role: string, text: string): Message => ({
  seq,
  role,
  text,
  ts: null,
});

/** 一个已稳定的两轮会话：U1 A1 U2 A2。 */
const convo: Message[] = [
  msg(1, "user", "你好，你是谁"),
  msg(2, "assistant", "你好，我是 Claude。"),
  msg(3, "user", "帮我看看这个 bug"),
  msg(4, "assistant", "先看这一段…"),
];

describe("resolveForkAnchors", () => {
  it("counts and links only real transcript turns after the last summary notice", () => {
    const display = [msg(1, "user", "continue"), msg(2, "revert_notice", ""), msg(3, "user", "continue")];
    const notice = msg(4, "revert_notice", "");
    const orphan = msg(5, "assistant", "display only");
    const first = msg(6, "user", "continue");
    const answer = msg(7, "assistant", "new answer");
    const second = msg(8, "user", "continue");
    const rows = [...display, notice, orphan, first, answer, second];
    const { fork, previous } = indexTurnAnchors(rows);
    expect([...fork.keys()]).toEqual([first, answer, second]);
    expect([...previous.keys()]).toEqual([second]);
    expect(previous.get(second)).toBe(fork.get(first));
    expect(fork.get(first)).toEqual({ text: "continue", seq: 6, tail: 1 });
    expect(fork.get(second)).toEqual({ text: "continue", seq: 8, tail: 0 });
    expect(resolveForkAnchor(rows, display[2])).toBeNull();
    expect(resolveForkAnchor(rows, orphan)).toBeNull();
    expect(indexTurnAnchors([...display, notice])).toMatchObject({ current: null, preceding: null });
  });

  const anchorFor = (rows: Message[], row: Message) => resolveForkAnchors(rows).get(row) ?? null;

  it("resolves an assistant row to its own turn's user message", () => {
    expect(anchorFor(convo, convo[3])).toEqual({
      text: "帮我看看这个 bug",
      seq: 3, tail: 0,
    });
    // 第一条回复 → 第一轮提问。
    expect(anchorFor(convo, convo[1])).toEqual({
      text: "你好，你是谁",
      seq: 1, tail: 0,
    });
  });

  it("resolves a user row to its OWN turn (that turn is included in the branch)", () => {
    // 点用户提问 U2 = 从"U2/A2"这一轮的**末尾**分叉，所以分支里包含 U2 这一轮。
    // （点同一轮的助手回复必须给出同一个分叉点，否则同一轮点哪儿结果不同。）
    expect(anchorFor(convo, convo[2])).toEqual({
      text: "帮我看看这个 bug",
      seq: 3, tail: 0,
    });
    expect(anchorFor(convo, convo[0])).toEqual({
      text: "你好，你是谁",
      seq: 1, tail: 0,
    });
    expect(anchorFor(convo, convo[2])).toEqual(
      anchorFor(convo, convo[3]),
    );
  });

  it("returns null when the turn's user message is not loaded", () => {
    // 虚拟化/分页把该轮提问裁在窗口外：宁可不给入口，也不猜位置。
    const tailOnly = [msg(9, "assistant", "回答")];
    expect(anchorFor(tailOnly, tailOnly[0])).toBeNull();
  });

  it("skips card rows (grant / question / plan_review) when walking back", () => {
    const withCard: Message[] = [
      msg(1, "user", "提问"),
      msg(2, "grant", "授权"),
      msg(3, "question", "问答"),
      msg(4, "assistant", "回答"),
    ];
    expect(anchorFor(withCard, withCard[3])).toEqual({
      text: "提问",
      seq: 1, tail: 0,
    });
  });

  it("locates a blank-text turn (image-only) instead of hiding the entry", () => {
    // 纯图片轮：定位得到（seq 有效），但文本为空。返回 null 会让入口直接消失，
    // 用户分不清"这条消息不支持"还是"功能坏了"——所以这里要求拿到一个 text 为空、
    // seq 正确的锚点，由调用方置灰并给出原因。
    const blank: Message[] = [msg(1, "user", "   "), msg(2, "assistant", "图")];
    expect(anchorFor(blank, blank[1])).toEqual({ text: "   ", seq: 1, tail: 0 });
    expect(anchorFor(blank, blank[1])?.text.trim()).toBe("");
  });

  it("returns null for an empty list", () => {
    expect(anchorFor([], msg(1, "assistant", "x"))).toBeNull();
  });

  it("matches a backward search and a suffix count for every row, even with repeated text and seq", () => {
    const row = fc.tuple(
      fc.integer({ min: 0, max: 4 }),
      fc.constantFrom("user", "assistant", "tool", "question", "grant", "plan_review"),
      fc.constantFrom("继续", "", "  ", "🙂", "问题\n\n## Agent Role and Instructions"),
    ).map(([seq, role, text]) => msg(seq, role, text));
    fc.assert(fc.property(fc.array(row, { maxLength: 48 }), rows => {
      const anchors = resolveForkAnchors(rows);
      for (let i = 0; i < rows.length; i++) {
        const user = rows.slice(0, i + 1).findLast(m => m.role === "user");
        const tail = rows.slice(i + 1).filter(m => m.role === "user" && m.text === user?.text).length;
        expect(anchors.get(rows[i])).toEqual(user && { text: user.text, seq: user.seq, tail });
      }
    }), { seed: 20261211, numRuns: 150 });
  });

  it("reuses the same anchor across renders and rows of one turn", () => {
    const anchors = resolveForkAnchors(convo);
    const again = resolveForkAnchors([...convo]);
    for (const message of convo) {
      expect(again.get(message)).toBe(anchors.get(message));
    }
    expect(anchors.get(convo[2])).toBe(anchors.get(convo[3]));
    expect(anchors.get({ ...convo[2] })).toBeUndefined();
  });

  it("首条 user 之前的行没有锚点", () => {
    const rows = [msg(1, "assistant", "开场白"), msg(2, "user", "问题")];
    const anchors = resolveForkAnchors(rows);
    expect(anchors.get(rows[0])).toBeUndefined();
    expect(anchors.get(rows[1])).toEqual({ text: "问题", seq: 2, tail: 0 });
  });

  it("卡片行（非 user）不切断已有锚点", () => {
    const rows = [
      msg(1, "user", "问题"),
      msg(2, "tool", "授权卡片"),
      msg(3, "assistant", "回答"),
    ];
    const anchors = resolveForkAnchors(rows);
    // 卡片行与它后面的助手行都归到同一条 user 消息上。
    expect(anchors.get(rows[1])).toEqual({ text: "问题", seq: 1, tail: 0 });
    expect(anchors.get(rows[2])).toEqual({ text: "问题", seq: 1, tail: 0 });
  });
});
describe("resolveForkAnchors 的 tail（从尾部数的同文本序号）", () => {
  it("连发同样文本时给出 2/1/0，供后端精确定位", () => {
    // 真机 bug：连发三次「继续」，点中间那条分叉却拿到全部三轮。前端 seq 与后端
    // 解析 seq 不同源，所以改由 tail 消歧（只依赖出现顺序，与编号无关）。
    const rows = [msg(1, "user", "继续"), msg(2, "user", "继续"), msg(3, "user", "继续")];
    const anchors = resolveForkAnchors(rows);
    expect(anchors.get(rows[0])?.tail).toBe(2);
    expect(anchors.get(rows[1])?.tail).toBe(1);
    expect(anchors.get(rows[2])?.tail).toBe(0);
  });

  it("不同文本各自从 0 开始数", () => {
    const rows = [msg(1, "user", "甲"), msg(2, "user", "乙"), msg(3, "user", "甲")];
    const anchors = resolveForkAnchors(rows);
    expect(anchors.get(rows[0])?.tail).toBe(1);
    expect(anchors.get(rows[1])?.tail).toBe(0);
    expect(anchors.get(rows[2])?.tail).toBe(0);
  });
});

describe("resolvePreviousTurnAnchor（编辑/撤回用的锚点：目标这一轮之前那一轮）", () => {
  it("返回目标消息自己那一轮之前最近一轮的锚点", () => {
    // U1 A1 U2 A2 —— 编辑/撤回 U2（或 A2）时，分叉点要落在 U1 这一轮，
    // 让分支排除 U2/A2 整轮。
    expect(resolvePreviousTurnAnchor(convo, convo[2])).toEqual({
      text: "你好，你是谁",
      seq: 1,
      tail: 0,
    });
    // 点中助手回复 A2 时，跟点中它那一轮的 U2 结果一致。
    expect(resolvePreviousTurnAnchor(convo, convo[3])).toEqual(
      resolvePreviousTurnAnchor(convo, convo[2]),
    );
  });

  it("目标是会话第一轮时返回 null——没有更早的一轮可以当分叉点", () => {
    expect(resolvePreviousTurnAnchor(convo, convo[0])).toBeNull();
    // 第一轮的助手回复同理。
    expect(resolvePreviousTurnAnchor(convo, convo[1])).toBeNull();
  });

  it("跳过卡片行（授权/问答/计划）往回找，不被它们挡住", () => {
    const withCard: Message[] = [
      msg(1, "user", "第一轮"),
      msg(2, "assistant", "第一轮回复"),
      msg(3, "user", "第二轮"),
      msg(4, "grant", "授权"),
      msg(5, "question", "问答"),
      msg(6, "assistant", "第二轮回复"),
    ];
    expect(resolvePreviousTurnAnchor(withCard, withCard[5])).toEqual({
      text: "第一轮",
      seq: 1,
      tail: 0,
    });
  });

  it("目标消息不在列表里时返回 null，不瞎猜位置", () => {
    const outside = msg(99, "user", "不在列表里");
    expect(resolvePreviousTurnAnchor(convo, outside)).toBeNull();
  });

  it("连发多条相同文本时，前一轮的 tail 编号跟 resolveForkAnchors 一致", () => {
    const repeats: Message[] = [
      msg(1, "user", "继续"),
      msg(2, "assistant", "回复1"),
      msg(3, "user", "继续"),
      msg(4, "assistant", "回复2"),
      msg(5, "user", "继续"),
      msg(6, "assistant", "回复3"),
    ];
    // 编辑/撤回最后一轮时，前一轮锚点应该命中"继续"的第二次出现（tail=1，
    // 从尾部数：第三次是 0，第二次是 1，第一次是 2）。
    expect(resolvePreviousTurnAnchor(repeats, repeats[5])).toEqual({
      text: "继续",
      seq: 3,
      tail: 1,
    });
  });
});

describe("resolvePreviousTurnAnchors（批量版本，时间线渲染实际用这个）", () => {
  it("跟逐条调用单条版本的结果一致（每一行都对得上）", () => {
    const withCard: Message[] = [
      msg(1, "user", "第一轮"),
      msg(2, "assistant", "第一轮回复"),
      msg(3, "user", "第二轮"),
      msg(4, "grant", "授权"),
      msg(5, "question", "问答"),
      msg(6, "assistant", "第二轮回复"),
      msg(7, "user", "第三轮"),
    ];
    const batch = resolvePreviousTurnAnchors(withCard);
    for (const row of withCard) {
      expect(batch.get(row) ?? null).toEqual(resolvePreviousTurnAnchor(withCard, row));
    }
  });

  it("空列表返回空 map，不抛错", () => {
    expect(resolvePreviousTurnAnchors([]).size).toBe(0);
  });
});
