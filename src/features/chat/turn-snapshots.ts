import { ipc } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";

/**
 * 每轮文件快照的前端挂载点：发消息前、轮次结束时各调一次
 * `ipc.captureTurnSnapshot`，为撤回/编辑功能存一份工作区状态。
 *
 * 跟 Fork 同样的前提——只在**已有会话**（`sessionId` 非空）上才有意义，
 * 没有落盘的转录本就没有东西可以定位。brand-new 会话的第一轮没有这个
 * 能力，这不是偷工减料，是跟 `forkSession`/`requestFork`（见
 * `MessageTimeline.tsx` 的 `if (!scoped?.sessionId) return;`）完全一致
 * 的既有先例：这类"按历史消息定位"的操作本来就要求会话已经存在。
 *
 * 失败全部吞掉（best-effort）：快照存不上不该挡住发消息。调用方（会话
 * store）不等待这两个调用的结果。
 */

/** 这一轮用户消息对应的 `ForkAnchor`：发消息时这段文本还没有写进转录本，
 *  是即将成为的"最新一条同文本消息"，所以 `tailOccurrence` 恒为 0——跟
 *  `resolveForkAnchors` 本身"从尾部数"的定义一致（0 = 最新一次）。*/
export function pendingTurnAnchor(promptText: string): {
  userTextSha256: string;
  tailOccurrence: number;
} {
  return { userTextSha256: sha256Hex(promptText), tailOccurrence: 0 };
}

/** 发消息前：工作区"这一轮开始前"的状态。不阻塞发送——调用方 fire-and-
 *  forget，这里内部吞掉异常。 */
export function captureBeforeTurn(
  engine: string,
  sessionId: string | null,
  workspacePath: string,
  promptText: string,
): void {
  if (!sessionId) return;
  const anchor = pendingTurnAnchor(promptText);
  // try/catch 包住整次调用，不止 .catch(): 如果 ipc.captureTurnSnapshot
  // 本身不存在（旧后端、或测试里 mock 的 ipc 没有这个方法），直接调用
  // 会在 Promise 链还没接上 .catch() 之前就同步抛出 TypeError，照样能
  // 打断调用方（真实回归：发消息流程被这里的异常打断过）。
  try {
    void ipc.captureTurnSnapshot?.(engine, sessionId, workspacePath, anchor, "before")?.catch(() => {});
  } catch {
    // best-effort：快照存不上不该挡住发消息。
  }
}

/** 轮次结束时：工作区"这一轮结束后"的状态，供撤回比对冲突。*/
export function captureAfterTurn(
  engine: string,
  sessionId: string | null,
  workspacePath: string,
  promptText: string,
): void {
  if (!sessionId) return;
  const anchor = pendingTurnAnchor(promptText);
  try {
    void ipc.captureTurnSnapshot?.(engine, sessionId, workspacePath, anchor, "after")?.catch(() => {});
  } catch {
    // best-effort：同上。
  }
}
