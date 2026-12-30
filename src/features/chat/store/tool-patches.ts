import type { Message, TodosPayload } from "@/lib/ipc";

export interface ToolMessageInput {
  runId?: string;
  runPhase?: number;
  text: string;
  path?: string | null;
  todos?: TodosPayload | null;
  args?: unknown;
  patch?: boolean;
  result?: unknown;
  partialResult?: boolean;
  /** The engine's id for the call. A result patch pairs to its call on this
   *  rather than on the tool name, which collides across parallel calls of
   *  the same tool (four `TaskCreate` in one batch all share a name). */
  toolCallId?: string | null;
}

// A transcript can supply a call id without a runtime run id. The original
// phase may match it, but a reopen must never patch an earlier phase.
export function matchesToolOwner(row: Message, runId?: string, runPhase = 0): boolean {
  return (!runId || !row.runId || row.runId === runId) && (row.runPhase ?? 0) === runPhase;
}

/** One batch only. Keep positions, never the array itself: the caller can
 * switch to a private copy while settling live rows or applying a patch. */
export class ToolPatchIndex {
  private readonly emptyTools = new Map<string, { indices: number[]; cursor: number }>();
  private readonly indicesBySeq = new Map<number, number[]>();
  private lastSeq = -Infinity;
  private readonly toolIndices: number[] = [];
  private readonly resultTargets = new Map<string, { scanned: number; index: number }>();
  private readonly callRows = new Map<string, number>();
  private hasResults = false;
  private unscanned: number;

  constructor(
    tools: readonly ToolMessageInput[], messages: readonly Message[], ordered: number,
    private readonly runId?: string, private readonly runPhase = 0,
  ) {
    for (const tool of tools) {
      if (!tool.patch) continue;
      if (tool.toolCallId) this.callRows.set(tool.toolCallId, -1);
      else if (tool.result === undefined) this.emptyTools.set(tool.text, { indices: [], cursor: 0 });
      else this.hasResults = true;
    }
    // Name-based matching still needs the whole history. For id-only
    // batches, index just the unverified suffix and look back on demand.
    this.unscanned = this.hasResults || this.emptyTools.size ? 0 : ordered;
    if (this.unscanned) this.lastSeq = messages[this.unscanned - 1].seq;
  }

  get start() {
    return this.unscanned;
  }

  get ordered() {
    return !this.indicesBySeq.size;
  }

  private indexSeq(seq: number, index: number) {
    const indices = this.indicesBySeq.get(seq);
    if (indices) indices.push(index);
    else this.indicesBySeq.set(seq, [index]);
  }

  add(messages: readonly Message[], message: Message, index: number) {
    // Only allocate the full index for legacy histories with equal or
    // out-of-order seqs. Reconstruct the already scanned prefix once.
    const seq = message.seq;
    if (this.indicesBySeq.size || !(seq > this.lastSeq)) {
      if (!this.indicesBySeq.size) {
        for (let i = 0; i < index; i++) this.indexSeq(messages[i].seq, i);
      }
      this.indexSeq(seq, index);
    }
    this.lastSeq = seq;
    if (message.role !== "tool" || !matchesToolOwner(message, this.runId, this.runPhase)) return;
    if (this.hasResults) this.toolIndices.push(index);
    if (this.callRows.size && message.toolCallId && this.callRows.has(message.toolCallId)) {
      this.callRows.set(message.toolCallId, index);
    }
    if (this.emptyTools.size && message.args == null) this.emptyTools.get(message.text)?.indices.push(index);
  }

  targets(messages: readonly Message[], tool: ToolMessageInput): readonly number[] | undefined {
    const target = this.findTarget(messages, tool);
    if (target < 0) return;
    return this.indicesBySeq.get(messages[target].seq) ?? [target];
  }

  private findTarget(messages: readonly Message[], tool: ToolMessageInput): number {
    // Neither an explicit unknown id nor partial command output can
    // fall back to a different call with a similar name.
    if (tool.toolCallId) {
      // Keep the latest occurrence for each requested id, scanning each
      // older position at most once, even for missing or repeated ids.
      while (this.unscanned && this.callRows.get(tool.toolCallId) === -1) {
        const index = --this.unscanned;
        const row = messages[index];
        if (row.role === "tool" && row.toolCallId && this.callRows.get(row.toolCallId) === -1 &&
            matchesToolOwner(row, this.runId, this.runPhase)) {
          this.callRows.set(row.toolCallId, index);
        }
      }
      return this.callRows.get(tool.toolCallId) ?? -1;
    }
    if (tool.partialResult) return -1;
    if (tool.result !== undefined) return this.latestResultTarget(messages, tool.text);
    const queue = this.emptyTools.get(tool.text);
    if (!queue) return -1;
    while (queue.cursor < queue.indices.length && messages[queue.indices[queue.cursor]].args != null) {
      queue.cursor++;
    }
    return queue.indices[queue.cursor] ?? -1;
  }

  private latestResultTarget(messages: readonly Message[], text: string): number {
    const cached = this.resultTargets.get(text);
    let target = cached?.index ?? -1;
    for (let offset = this.toolIndices.length - 1; offset >= (cached?.scanned ?? 0); offset--) {
      const index = this.toolIndices[offset];
      if (!text || messages[index].text.includes(text)) {
        target = index;
        break;
      }
    }
    this.resultTargets.set(text, { scanned: this.toolIndices.length, index: target });
    return target;
  }
}

/** Legacy rows sharing a seq may share argument patches or plain text
 * filling an empty row. Never copy a structured receipt across ids or
 * overwrite another call's result. Return the original row for no-ops. */
export function applyToolPatch(message: Message, tool: ToolMessageInput): Message {
  const { path, todos, args, result, partialResult, toolCallId } = tool;
  if (toolCallId && message.toolCallId !== toolCallId && result !== undefined &&
      (partialResult || typeof result !== "string" || message.result !== undefined)) return message;
  const patchFields = result !== undefined
    ? { result, ...(todos ? { todos } : {}) }
    : {
        path: path ?? message.path,
        ...(todos ? { todos } : {}),
        ...(args !== undefined ? { args } : {}),
      };
  const unchanged = Object.entries(patchFields)
    .every(([field, value]) => sameToolValue(message[field as keyof Message], value));
  return unchanged ? message : { ...message, ...patchFields };
}

export function sameToolValue(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  const pending: Array<[unknown, unknown]> = [[left, right]];
  const seen = new WeakMap<object, object>();
  while (pending.length) {
    const [current, incoming] = pending.pop()!;
    if (Object.is(current, incoming)) continue;
    if (!current || !incoming || typeof current !== "object" || typeof incoming !== "object") return false;
    const prototype = Object.getPrototypeOf(current);
    if (prototype !== Object.getPrototypeOf(incoming)) return false;
    if (Array.isArray(current)) {
      if (current.length !== (incoming as unknown[]).length) return false;
    } else if (prototype !== Object.prototype && prototype !== null) {
      return false;
    }
    const previous = seen.get(current);
    if (previous) {
      if (previous !== incoming) return false;
      continue;
    }
    seen.set(current, incoming);
    const keys = Object.keys(current);
    if (keys.length !== Object.keys(incoming).length) return false;
    for (const key of keys) {
      if (!Object.hasOwn(incoming, key)) return false;
      pending.push([(current as Record<string, unknown>)[key], (incoming as Record<string, unknown>)[key]]);
    }
  }
  return true;
}
