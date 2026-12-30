import type { Message } from "@/lib/ipc";

/**
 * 分叉点解算：以「该轮的用户消息」为定位键。
 *
 * 为什么不用被点击消息自身的文本：一条 assistant 记录在 `fold_rows` 里会被
 * `claude_flush_text` 拆成多行（遇 thinking / tool_use 先把累积文本单独
 * flush），前端存的那一段与后端那一行**不保证全等**。而用户轮没有这些块，
 * 一条 `user` 记录严格对应一行、文本全等（design §3.3）。
 *
 * 返回 `text` 必须是 store 里的**原始** `message.text`：后端拿它去比对转录本
 * 里的用户文本，显示层 strip 过的文本会对不上。
 *
 * 找不到前置用户消息（列表被裁剪到该轮之后）时返回 null——调用方据此不显示
 * 分叉入口，绝不猜一个位置出来。
 */
export function resolveForkAnchor(
  neighbors: readonly Message[],
  message: Message,
): { text: string; seq: number } | null {
  const end = neighbors.indexOf(message);
  if (end <= neighbors.findLastIndex((row) => row.role === "revert_notice")) return null;
  // 用户行**包含它自己**：点用户提问这一轮，分叉点就该是"这一轮结束"，也就是
  // 分支要**包含**用户点的那一轮（点「请教一个数学题」→ 分支里有这一轮 +
  // 之前全部）。若从 `from - 1` 起扫，点用户气泡会退到上一轮结束，把用户刚点
  // 的那一轮排除掉——与点同一轮的助手回复给出不同结果，是错的。
  for (let i = end; i >= 0; i -= 1) {
    const row = neighbors[i];
    if (row.role === "revert_notice") break;
    // 卡片行（授权 / 问答 / 计划）不是对话轮次，跳过。
    if (row.role !== "user") continue;
    // 纯图片轮**照样算定位成功**，只是文本为空：锚点是拿文本摘要去转录本里比对的，
    // 空文本没有可用的摘要（所有纯图片轮共享同一个 `""` 摘要，无法区分），所以这种
    // 情况由调用方置灰并说明原因，而**不是**返回 null。返回 null 会让入口直接消失，
    // 用户分不清"这条消息不支持"还是"功能坏了/记错了位置"。
    return { text: row.text, seq: row.seq };
  }
  return null;
}

/** 一条消息的分叉锚点：该轮用户消息的原始文本、seq，以及**从尾部数**的同文本序号。 */
export type ForkAnchorTarget = {
  text: string;
  seq: number;
  tail: number;
  transcriptTimestamp?: string;
  liveTurnId?: string;
};

/**
 * 一次性算出**每条消息**的锚点（用户行取自己，之后的行取最近的前一条用户行）。
 *
 * 为什么不再逐行调 `resolveForkAnchor`：那样每行都要对自己的 `neighbors` 做一次
 * `indexOf`，长列表里是 O(n²)。改成在这里一趟算完（O(n)），每行只拿自己那一份。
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

export function anchorOfUserRow(row: Message, tail: number): ForkAnchorTarget {
  const cached = forkAnchorCache.get(row);
  if (cached && cached.text === row.text && cached.seq === row.seq && cached.tail === tail) {
    return cached;
  }
  const next: ForkAnchorTarget = {
    text: row.text,
    seq: row.seq,
    tail,
    ...(row.liveTurnId ? { liveTurnId: row.liveTurnId } : row.ts ? { transcriptTimestamp: row.ts } : {}),
  };
  forkAnchorCache.set(row, next);
  return next;
}

export function resolveForkAnchors(
  neighbors: readonly Message[],
): ReadonlyMap<Message, ForkAnchorTarget> {
  return indexTurnAnchors(neighbors).fork;
}

export function indexTurnAnchors(neighbors: readonly Message[]) {
  // 摘要续接保留旧问题供阅读。只有最后一条提示之后的行属于新转录本。
  let start = 0;
  const userAnchors = new Map<Message, ForkAnchorTarget>();
  const seen = new Map<string, number>();
  for (let i = neighbors.length - 1; i >= 0; i--) {
    const row = neighbors[i];
    if (row.role === "revert_notice") {
      start = i + 1;
      break;
    }
    if (row.role !== "user") continue;
    const tail = seen.get(row.text) ?? 0;
    userAnchors.set(row, anchorOfUserRow(row, tail));
    seen.set(row.text, tail + 1);
  }
  const fork = new Map<Message, ForkAnchorTarget>();
  const previous = new Map<Message, ForkAnchorTarget>();
  let current: ForkAnchorTarget | null = null;
  let preceding: ForkAnchorTarget | null = null;
  let previousOutput: Message | undefined;
  for (let i = start; i < neighbors.length; i++) {
    const row = neighbors[i];
    if (row.role === "user") {
      preceding = current;
      current = userAnchors.get(row)!;
      previousOutput = undefined;
    } else if (row.role === "assistant" || row.role === "tool" || row.role === "thinking") {
      // A late observed turn without its prompt must not inherit an older fork point.
      if (previousOutput && row.observedTurn !== previousOutput.observedTurn) {
        current = null;
        preceding = null;
      }
      previousOutput = row;
    }
    if (current) fork.set(row, current);
    if (preceding) previous.set(row, preceding);
  }
  return { fork, previous, current, preceding };
}

/**
 * 编辑/撤回用的锚点：目标消息 M **自己这一轮之前**那一轮的用户消息锚点。
 *
 * 方向跟 `resolveForkAnchor`/`resolveForkAnchors` 正相反——那两个给的是
 * 「继续对话」用的锚点，分支**包含**点中的那一轮；编辑/撤回要把 M 这一轮
 * 整个排除掉（M 本身要被替换/撤销），所以分叉点必须落在 M 的**前一轮**，
 * 让 `fork_keep_count` 的"锚点轮之后第一条 user 记录"边界正好停在 M 处。
 *
 * 必须先定位 M **自己这一轮**的起点（往回找最近的 user 行，M 本身是
 * user 行就是它自己），再从那个起点继续往前找上一条 user 行——不能直接
 * 从 M 的上一行往回扫：M 是助手回复时，往回扫到的第一条 user 行正是
 * M 自己那一轮的提问，不是"前一轮"，这是会把编辑/撤回的分叉点定错的
 * 真实 bug（固定下来，别在后续重构里退回去）。
 *
 * 返回 `null` 表示当前加载的消息中没有前一轮。确认撤回时会补齐更早的分页。
 *
 * 一次只问一条消息；时间线整体渲染要给**每一行**都算，走下面的批量版本
 * `resolvePreviousTurnAnchors`（跟 `resolveForkAnchors` 一样一次扫完整
 * 个列表），不要在循环里对每一行各调一次这个单条版本——那是 O(n²)。
 */
export function resolvePreviousTurnAnchor(
  neighbors: readonly Message[],
  message: Message,
): ForkAnchorTarget | null {
  if (neighbors.indexOf(message) < 0) return null;
  return resolvePreviousTurnAnchors(neighbors).get(message) ?? null;
}

/**
 * `resolvePreviousTurnAnchor` 的批量版本：一次扫完整个列表，给每一条消息
 * （不论 user/assistant，还是夹在轮次中间的卡片行）都算出它所属那一轮
 * **之前**一轮的锚点。时间线渲染用这个，不要对每一行各调一次单条版本。
 *
 * 做法：跟着 `resolveForkAnchors` 已经算好的"每条 user 行自己的锚点"走
 * 一遍，维护「上一条 user 行的锚点」和「上上条（= 当前轮次之前那轮）的
 * 锚点」两个滚动变量——遇到新的 user 行就说明进入了新的一轮，这时把
 * 「之前那个滚动值」定为这一轮的"前一轮"，然后再更新滚动值。 */
export function resolvePreviousTurnAnchors(
  neighbors: readonly Message[],
): ReadonlyMap<Message, ForkAnchorTarget> {
  return indexTurnAnchors(neighbors).previous;
}
