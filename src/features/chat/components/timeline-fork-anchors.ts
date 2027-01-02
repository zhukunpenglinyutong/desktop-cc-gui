import type { Message } from "@/lib/ipc";
import { type TimelineRow } from "./timeline-rows";

/** 与后端 `normalize_extracted_row`（`clean_user_turn` -> `trim`）对齐的文本归一化：
 *  首尾空格与换行不影响同文本匹配和计数。纯空白行仍保留 `text` 供 UI 判为 `imageOnly`。 */
export function normalizeForkAnchorText(text: string): string {
  return text.trim();
}

/** 一条消息的分叉锚点：该轮用户消息原文、seq、从尾部数的同文本序号、窗口内同文本总数及记录 ID。 */
export type ForkAnchorTarget = {
  text: string;
  seq: number;
  tail: number;
  sameTextCount?: number;
  userEntryId?: string;
};

/**
 * 一次性算出**每条消息**的锚点（用户行取自己，之后的行取最近的前一条用户行）。
 *
 * 分叉按转录本里的用户原文定位。助手回答可能被工具或思考切成多段，气泡也可能
 * 隐去用户的智能体指令，所以直接使用用户行的 message.text。只有图片的提问保留
 * 空文本锚点，供 UI 置灰。若历史从半轮开始，第一条用户行之前的消息没有锚点。
 *
 * ⚠️ **锚点对象必须跨 render 复用**：`forkAnchor` 是行组件（`memo` 默认浅比较）的
 * prop，如果每次算 map 都新建对象字面量，引用每轮都变——行级 `memo` 就白做了。
 * 所以按消息引用缓存一份，内容没变就返回同一个对象。
 *
 * **`tail` + `sameTextCount` + `userEntryId` 共同消歧**：
 * - 已落盘并带 `entryId` 的消息优先由后端按记录 ID 精确命中；
 * - 无 ID 时按归一化后的 `normalizeForkAnchorText(text)` 统计 `tail` 与 `sameTextCount`，
 *   避免首尾空格/换行失配，并在前端存在尚未落盘的重复提问时让后端拒绝盲猜、提示刷新重试。
 *
 * 复杂度：O(n)（倒序数 tail 与总数一趟 + 正序分发一趟）。
 */

/** 按消息引用缓存锚点对象：关键字段不变就复用同一个引用。 */
const forkAnchorCache = new WeakMap<Message, ForkAnchorTarget>();

function anchorOfUserRow(
  row: Message,
  tail: number,
  sameTextCount: number,
): ForkAnchorTarget {
  const userEntryId = row.entryId || undefined;
  const count = sameTextCount > 1 ? sameTextCount : undefined;
  const cached = forkAnchorCache.get(row);
  if (
    cached &&
    cached.text === row.text &&
    cached.seq === row.seq &&
    cached.tail === tail &&
    cached.sameTextCount === count &&
    cached.userEntryId === userEntryId
  ) {
    return cached;
  }
  const next: ForkAnchorTarget = {
    text: row.text,
    seq: row.seq,
    tail,
    ...(count !== undefined ? { sameTextCount: count } : {}),
    ...(userEntryId ? { userEntryId } : {}),
  };
  forkAnchorCache.set(row, next);
  return next;
}

export function resolveForkAnchors(
  neighbors: readonly Message[],
): ReadonlyMap<Message, ForkAnchorTarget> {
  // 先倒序数「这条之后还有几条归一化后相同的文本」，同时统计窗口内该文本的总条数。
  const tailOf = new Map<Message, number>();
  const seen = new Map<string, number>();
  for (let i = neighbors.length - 1; i >= 0; i -= 1) {
    const row = neighbors[i];
    if (row.role !== "user") continue;
    const key = normalizeForkAnchorText(row.text);
    const tail = seen.get(key) ?? 0;
    tailOf.set(row, tail);
    seen.set(key, tail + 1);
  }
  const anchors = new Map<Message, ForkAnchorTarget>();
  let current: ForkAnchorTarget | null = null;
  let previousOutput: Message | undefined;
  for (const row of neighbors) {
    // 卡片行（授权 / 问答 / 计划）不是对话轮次：`continue` 而不是清空 `current`，
    // 它们夹在轮次中间，不该切断已有锚点。
    if (row.role === "user") {
      const key = normalizeForkAnchorText(row.text);
      current = anchorOfUserRow(row, tailOf.get(row) ?? 0, seen.get(key) ?? 1);
      previousOutput = undefined;
    } else if (row.role === "assistant" || row.role === "tool" || row.role === "thinking") {
      // An observed follow-up without its prompt cannot fork at the older question.
      if (previousOutput && row.observedTurn !== previousOutput.observedTurn) current = null;
      previousOutput = row;
    }
    if (current) anchors.set(row, current);
  }
  return anchors;
}

/** 取某一行的锚点；非消息行（过程组 / 压缩痕迹）没有锚点。 */
export function forkAnchorFor(
  row: TimelineRow,
  anchors: ReadonlyMap<Message, ForkAnchorTarget>,
): ForkAnchorTarget | null {
  return row.kind === "msg" ? (anchors.get(row.message) ?? null) : null;
}
