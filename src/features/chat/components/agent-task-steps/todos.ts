import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { type Message, type TodoItem, type TodosPayload } from "@/lib/ipc";
import { awaitingObservedOutput, currentTurnMessages, joinedRunHistory, runRowsOf } from "./history";

/**
 * Fold todo tool payloads across the whole loaded session into the current
 * list. Two wire semantics: `replace` snapshots swap the list outright
 * (TodoWrite-style full rewrites, init/clear ops); otherwise the payload is
 * a patch matched by id or content (start/done/block/unblock), and "dropped"
 * removes the item. Session-scoped like the edited-files pill.
 */
function parseTodoFromResult(result: unknown): TodosPayload | null {
  if (!result) return null;
  let parsed = result;
  if (typeof result === "string") {
    // Only the phases envelope is JSON text. Shell output and file bodies —
    // the overwhelming majority of tool results — would otherwise pay a
    // throwing JSON.parse (stack capture included) on every fold, which is
    // what made a long session's status strip cost ~150ms per stream flush.
    if (!result.includes('"phases"')) return null;
    try {
      parsed = JSON.parse(result);
    } catch {
      return null;
    }
  }
  if (!parsed || typeof parsed !== "object") return null;
  const record = parsed as Record<string, unknown>;
  const details = record.details && typeof record.details === "object"
    ? record.details as Record<string, unknown>
    : record;
  const phases = details.phases;
  if (!Array.isArray(phases)) return null;
  const items: TodoItem[] = [];
  for (const phase of phases) {
    if (!phase || typeof phase !== "object") continue;
    const phaseName = typeof (phase as Record<string, unknown>).name === "string"
      ? ((phase as Record<string, unknown>).name as string).trim()
      : typeof (phase as Record<string, unknown>).phase === "string"
        ? ((phase as Record<string, unknown>).phase as string).trim()
        : undefined;
    const tasks = (phase as Record<string, unknown>).tasks;
    if (!Array.isArray(tasks)) continue;
    for (const task of tasks) {
      if (!task || typeof task !== "object") continue;
      const t = task as Record<string, unknown>;
      const content = typeof t.content === "string" ? t.content.trim() : "";
      if (!content) continue;
      const rawStatus = typeof t.status === "string" ? t.status.trim().toLowerCase() : "";
      let status: TodoItem["status"] = "pending";
      if (rawStatus === "completed" || rawStatus === "complete" || rawStatus === "done") {
        status = "complete";
      } else if (rawStatus === "in_progress" || rawStatus === "active" || rawStatus === "running") {
        status = "active";
      } else if (rawStatus === "blocked") {
        status = "blocked";
      } else if (rawStatus === "abandoned" || rawStatus === "dropped") {
        status = "dropped";
      }
      const reason = typeof t.blocker === "string" ? t.blocker.trim() : typeof t.reason === "string" ? t.reason.trim() : undefined;
      const detail = typeof t.detail === "string" ? t.detail.trim() : typeof t.description === "string" ? t.description.trim() : undefined;
      items.push({
        content,
        status,
        phase: phaseName || (typeof t.phase === "string" ? t.phase.trim() : undefined),
        reason: reason || undefined,
        detail: detail || undefined,
      });
    }
  }
  if (items.length === 0) return null;
  return { items, replace: true };
}

/** A message's result never changes in place — the store replaces the row
 *  when it patches — so the parse is cached per message identity. The fold
 *  itself runs on every stream flush over the whole session. */
const todoPayloadCache = new WeakMap<Message, TodosPayload | null>();
export function todoPayloadOf(message: Message): TodosPayload | null {
  if (message.role !== "tool" && message.role !== AGENT_STATUS_ROLE) return null;
  const cached = todoPayloadCache.get(message);
  if (cached !== undefined) return cached;
  const payload = parseTodoFromResult(message.result) ?? message.todos ?? null;
  todoPayloadCache.set(message, payload);
  return payload;
}

const runTodosCache = new WeakMap<Message[], TodoItem[]>();

/** Keep unfinished plans across turns, and hide a completed plan once a new turn starts. */
export function deriveRunTodos(messages: Message[], subagentHistory: Message[], observedTurn?: number): TodoItem[] {
  if (awaitingObservedOutput(messages, observedTurn)) {
    const prior = deriveRunTodos(messages, subagentHistory);
    return prior.some((item) => item.status !== "complete") ? prior : [];
  }
  const history = joinedRunHistory(messages, subagentHistory);
  const cached = runTodosCache.get(history);
  if (cached) return cached;
  const items = deriveTodoList(history);
  const current = items.some((item) => item.status !== "complete") || deriveTodoList(currentTurnMessages(history)).length
    ? items : [];
  runTodosCache.set(history, current);
  return current;
}

export function deriveTodoList(messages: Message[]): TodoItem[] {
  let items: TodoItem[] = [];
  const { tools, signals } = runRowsOf(messages);

  // Map taskId -> original task subject for Claude Code TaskCreate/TaskUpdate tracking
  const taskIdToContent = new Map<string, string>();
  for (const { row: message } of tools) {
    const toolName = message.text.toLowerCase();
    if (toolName.includes("taskcreate") || toolName.includes("task_create")) {
      const args = (message.args && typeof message.args === "object" ? message.args : {}) as Record<string, unknown>;
      const subject = typeof args.subject === "string" ? args.subject.trim() : "";
      if (subject && typeof message.result === "string") {
        const match = message.result.match(/Task\s*#?(\w+)/i);
        if (match) {
          taskIdToContent.set(match[1], subject);
        }
      }
    }
  }

  const lastSnapshot = signals.findLastIndex(({ row }) => todoPayloadOf(row)?.replace);
  for (let i = Math.max(0, lastSnapshot); i < signals.length; i++) {
    const payload = todoPayloadOf(signals[i].row);
    if (!payload) continue;
    if (payload.replace) {
      items = payload.items
        .filter((item) => item.status !== "dropped")
        .map((item) => ({ ...item, status: item.status ?? "pending" }));
      continue;
    }
    for (const patch of payload.items) {
      // Content is the fallback key for id-less items only: two tasks that
      // share a subject but carry different ids are two tasks.
      const mayBe = (item: TodoItem) => !patch.id || !item.id || item.id === patch.id;
      let idx = -1;
      if (patch.id) {
        idx = items.findIndex((item) => item.id === patch.id);
        if (idx < 0 && taskIdToContent.has(patch.id)) {
          const mappedContent = taskIdToContent.get(patch.id);
          idx = items.findIndex((item) => item.content === mappedContent && mayBe(item));
        }
      }
      if (idx < 0 && patch.content) {
        idx = items.findIndex((item) => item.content === patch.content && mayBe(item));
      }

      if (patch.status === "dropped") {
        if (idx >= 0) items = items.filter((_, j) => j !== idx);
        continue;
      }
      if (idx >= 0) {
        const existing = items[idx];
        items[idx] = {
          ...existing,
          ...patch,
          status: patch.status ?? existing.status,
          content: patch.content ? patch.content : existing.content,
          phase: patch.phase ?? existing.phase,
          reason: patch.reason ?? existing.reason,
          detail: patch.detail ?? existing.detail,
        };
      } else if (patch.content) {
        items.push({ ...patch, status: patch.status ?? "pending" });
      }
    }
  }
  return items;
}
