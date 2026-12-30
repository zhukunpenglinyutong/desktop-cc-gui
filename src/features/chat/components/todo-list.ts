import { AGENT_STATUS_ROLE, type Message, type TodoItem, type TodoPayloadItem, type TodosPayload } from "@/lib/ipc";

function todoStatus(value: unknown): TodoItem["status"] {
  const status = typeof value === "string" ? value.trim().toLowerCase() : "";
  if (["completed", "complete", "done"].includes(status)) return "complete";
  if (["in_progress", "active", "running"].includes(status)) return "active";
  if (status === "blocked") return "blocked";
  if (status === "abandoned" || status === "dropped") return "dropped";
  return "pending";
}

function text(value: unknown): string | undefined {
  return typeof value === "string" ? value.trim() : undefined;
}

function appendPhase(items: TodoItem[], value: unknown): void {
  if (!value || typeof value !== "object") return;
  const phase = value as Record<string, unknown>;
  const phaseName = text(phase.name) ?? text(phase.phase);
  if (!Array.isArray(phase.tasks)) return;
  for (const task of phase.tasks) {
    if (!task || typeof task !== "object") continue;
    const row = task as Record<string, unknown>;
    const content = text(row.content);
    if (!content) continue;
    items.push({
      content,
      status: todoStatus(row.status),
      phase: phaseName || text(row.phase),
      reason: (text(row.blocker) ?? text(row.reason)) || undefined,
      detail: (text(row.detail) ?? text(row.description)) || undefined,
    });
  }
}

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
  for (const phase of phases) appendPhase(items, phase);
  return items.length ? { items, replace: true } : null;
}

/** A message's result never changes in place — the store replaces the row
 *  when it patches — so the parse is cached per message identity. The fold
 *  itself runs on every stream flush over the whole session. */
const todoPayloadCache = new WeakMap<Message, TodosPayload | null>();
function todoPayloadOf(message: Message): TodosPayload | null {
  if (message.role !== "tool" && message.role !== AGENT_STATUS_ROLE) return null;
  const cached = todoPayloadCache.get(message);
  if (cached !== undefined) return cached;
  const payload = parseTodoFromResult(message.result) ?? message.todos ?? null;
  todoPayloadCache.set(message, payload);
  return payload;
}

/** TaskUpdate may carry only the id that TaskCreate returned. Index all rows
 * first so a late create receipt can still resolve an earlier patch. */
function taskSubjects(messages: Message[]): Map<string, string> {
  const subjects = new Map<string, string>();
  for (const message of messages) {
    if (message.role !== "tool" || typeof message.result !== "string") continue;
    const name = message.text.toLowerCase();
    if (!name.includes("taskcreate") && !name.includes("task_create")) continue;
    if (!message.args || typeof message.args !== "object") continue;
    const subject = text((message.args as Record<string, unknown>).subject);
    const match = subject && message.result.match(/Task\s*#?(\w+)/i);
    if (match) subjects.set(match[1], subject);
  }
  return subjects;
}

function patchIndex(items: TodoItem[], patch: TodoPayloadItem, subjects: ReadonlyMap<string, string>): number {
  // Never let equal subjects merge two distinct, known ids.
  const byContent = (value: string) =>
    items.findIndex(item => item.content === value && (!patch.id || !item.id || item.id === patch.id));
  if (patch.id) {
    const exact = items.findIndex(item => item.id === patch.id);
    if (exact >= 0) return exact;
    const subject = subjects.get(patch.id);
    if (subject) {
      const index = byContent(subject);
      if (index >= 0) return index;
    }
  }
  return patch.content ? byContent(patch.content) : -1;
}

/**
 * Fold todo tool payloads across the whole loaded session into the current
 * list. Two wire semantics: `replace` snapshots swap the list outright
 * (TodoWrite-style full rewrites, init/clear ops); otherwise the payload is
 * a patch matched by id or content (start/done/block/unblock), and "dropped"
 * removes the item. Session-scoped like the edited-files pill.
 */
export function deriveTodoList(messages: Message[]): TodoItem[] {
  const subjects = taskSubjects(messages);
  let items: TodoItem[] = [];
  for (const message of messages) {
    const payload = todoPayloadOf(message);
    if (!payload) continue;
    if (payload.replace) {
      items = payload.items
        .filter((item) => item.status !== "dropped")
        .map((item) => ({ ...item, status: item.status ?? "pending" }));
      continue;
    }
    for (const patch of payload.items) {
      const idx = patchIndex(items, patch, subjects);
      if (patch.status === "dropped") {
        if (idx >= 0) items.splice(idx, 1);
        continue;
      }
      if (idx >= 0) {
        const existing = items[idx];
        items[idx] = {
          ...existing,
          ...patch,
          status: patch.status ?? existing.status,
          content: patch.content || existing.content,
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
