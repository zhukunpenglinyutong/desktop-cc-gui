import type { Message } from "@/lib/ipc";
import { type TimelineRow } from "./timeline-rows";

/** 一条消息的分叉锚点：该轮用户消息的原始文本、seq，以及**从尾部数**的同文本序号。 */
export type ForkAnchorTarget = { text: string; seq: number; tail: number };

/** Live and reloaded transcripts compare text after normalizing line endings only. */
export function normalizeForkText(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}

/**
 * 一次性算出**每条消息**的锚点（用户行取自己，之后的行取最近的前一条用户行）。
 *
 * 分叉按转录本里的用户原文定位。助手回答可能被工具或思考切成多段，气泡也可能
 * 隐去用户的智能体指令，所以直接使用用户行的 message.text。只有图片的提问保留
 * 空文本锚点，供 UI 置灰。若历史从半轮开始，第一条用户行之前的消息没有锚点。
 *
 * ⚠️ **锚点对象必须跨 render 复用**：`forkAnchor` 是行组件（`memo` 默认浅比较）的
 * prop，如果每次算 map 都新建 `{text, seq}` 字面量，那么引用每轮都变——行级 `memo`
 * 就白做了（和当初直接把 `session.messages` 传下去是同一个后果）。所以按消息引用
 * 缓存一份，内容没变就返回同一个对象。`timeline-rows.ts` 的行缓存也依赖同一前提。
 *
 * **`tail` 是消歧的关键**：连发多条相同文本（「继续」×3）时，后端不能只靠 seq 判断
 * 用户点的是哪一条——前端的 seq 是本地累加的（卡片行也占号），与后端重新编号的 seq
 * 不同源，漂移一两格就会把「中间那条」判成最后一条（真机复现过）。`tail` 只数
 * "这条之后还有几条同样文本"，与编号无关；而前端窗口**总是转录本的尾部**（历史是
 * 往前插页），所以两边数出来一致——前提是界面已反映磁盘上的最新内容（限制见后端
 * `ForkAnchor::tail_occurrence` 的注释）。
 *
 * 复杂度：O(n)（倒序数 tail 一趟 + 正序分发一趟）。
 */

/** 按消息引用缓存锚点对象：`text` / `seq` / `tail` 不变就复用同一个引用。 */
const forkAnchorCache = new WeakMap<Message, ForkAnchorTarget>();

function anchorOfUserRow(row: Message, tail: number): ForkAnchorTarget {
  const text = row.forkText ?? row.text;
  const cached = forkAnchorCache.get(row);
  if (cached && cached.text === text && cached.seq === row.seq && cached.tail === tail) {
    return cached;
  }
  const next: ForkAnchorTarget = { text, seq: row.seq, tail };
  forkAnchorCache.set(row, next);
  return next;
}

export function resolveForkAnchors(
  neighbors: readonly Message[],
): ReadonlyMap<Message, ForkAnchorTarget> {
  // 先倒序数「这条之后还有几条同文本」：从尾部开始，同文本的计数只增不清。
  const tailOf = new Map<Message, number>();
  const seen = new Map<string, number>();
  for (let i = neighbors.length - 1; i >= 0; i -= 1) {
    const row = neighbors[i];
    if (row.role !== "user") continue;
    const text = normalizeForkText(row.forkText ?? row.text);
    const tail = seen.get(text) ?? 0;
    tailOf.set(row, tail);
    seen.set(text, tail + 1);
  }
  const anchors = new Map<Message, ForkAnchorTarget>();
  let current: ForkAnchorTarget | null = null;
  let previousOutput: Message | undefined;
  for (const row of neighbors) {
    // 卡片行（授权 / 问答 / 计划）不是对话轮次：`continue` 而不是清空 `current`，
    // 它们夹在轮次中间，不该切断已有锚点。
    if (row.role === "user") {
      current = anchorOfUserRow(row, tailOf.get(row) ?? 0);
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
