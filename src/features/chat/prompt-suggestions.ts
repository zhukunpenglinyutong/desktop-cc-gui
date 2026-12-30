import { useSyncExternalStore } from "react";
import type { EngineEventPayload } from "@/lib/events";

const MAX_SESSIONS = 128;
const MAX_TEXT_CHARS = 1000;
interface SuggestionState {
  runId: string;
  status: "running" | "done" | "error";
  text: string | null;
  dismissed: boolean;
  /** The original send still owns its dismissal while an older background
   * turn resumes on the same session before the send receipt arrives. */
  pendingId: string | null;
}
const suggestions = new Map<string, SuggestionState>();
// 只保留最近作废的运行编号。晚到的 launch / turn_resumed 不能重新登记旧预测。
const retiredRuns = new Set<string>();
function retire(runId: string): void {
  retiredRuns.add(runId);
  if (retiredRuns.size > MAX_SESSIONS) retiredRuns.delete(retiredRuns.values().next().value!);
}

const listeners = new Set<() => void>();
let enabled = false;

function notify(): void { for (const listener of listeners) listener(); }
function put(key: string, value: SuggestionState): void {
  suggestions.delete(key);
  suggestions.set(key, value);
  if (suggestions.size > MAX_SESSIONS) {
    const [oldKey, old] = suggestions.entries().next().value!;
    retire(old.runId);
    suggestions.delete(oldKey);
  }
  notify();
}
function suggestionText(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const raw = value.trim();
  if (
    !raw ||
    [...raw].length > MAX_TEXT_CHARS ||
    /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/u.test(raw)
  ) {
    return null;
  }
  const normalized = raw
    .split(/[\r\n\u2028\u2029]+/u)
    .map((line) => line.trim())
    .filter(Boolean)
    .join(" ");
  return normalized || null;
}

/** 历史读取只拥有发起时的回合，晚到的旧快照不能清除新发送。 */
export function captureSuggestionOwner(key: string): () => void {
  const owner = suggestions.get(key);
  return () => {
    if (owner && suggestions.get(key)?.runId === owner.runId) clearSessionSuggestion(key);
  };
}

export function clearSessionSuggestion(key: string): void {
  const current = suggestions.get(key);
  if (!current) return;
  retire(current.runId);
  suggestions.delete(key);
  notify();
}

export function clearAllSuggestions(): void {
  if (!suggestions.size) return;
  for (const { runId } of suggestions.values()) retire(runId);
  suggestions.clear();
  notify();
}

/** 只在内存保留当前回合的预测，不写入会话、输入历史或 localStorage。 */
export function setPromptSuggestionsEnabled(value: boolean): void {
  if (enabled === value) return;
  enabled = value;
  clearAllSuggestions();
}
function findRun(runId: string): [string, SuggestionState] | undefined {
  for (const pair of suggestions) if (pair[1].runId === runId) return pair;
}
/** 原生 id 可能先由 session 事件或发送回执给出，不能等下一条事件才迁移。 */
export function migratePromptSuggestionRun(runId: string, key: string): void {
  if (!enabled || suggestions.has(key) || key.startsWith("new:")) return;
  const source = findRun(runId);
  if (!source || !source[0].startsWith("new:")) return;
  suggestions.delete(source[0]);
  put(key, source[1]);
}
/** 重复 launch 幂等；后台续回合只刷新运行态，不重置用户已做的忽略。 */
export function beginPromptSuggestionTurn(
  key: string,
  runId: string,
  resumed = false,
  pending = false,
): void {
  if (!enabled) return;
  migratePromptSuggestionRun(runId, key);
  const current = suggestions.get(key);
  const sameRun = current?.runId === runId;
  if (pending) retiredRuns.delete(runId);
  else if (!sameRun && retiredRuns.has(runId)) return;
  // 已绑定的发送只能由自己的恢复事件重开，保护用户已经做出的忽略操作。
  if (resumed && current && !sameRun && !current.pendingId) {
    retire(runId);
    return;
  }
  if (!resumed && sameRun) return;
  const returningToSend = current?.pendingId === runId;
  // 旧后台回合可能在本端尚无记录时恢复。新发送的 launch 和回执都能确认它已过期。
  if (current && !resumed && (!current.pendingId || returningToSend)) retire(current.runId);
  const keepSend = returningToSend || (resumed && !!current?.pendingId);
  const pendingId = pending ? runId : keepSend ? current.pendingId : null;
  const dismissed = !!current?.dismissed && (keepSend || (resumed && sameRun));
  put(key, { runId, status: "running", text: null, dismissed, pendingId });
}
export function bindPromptSuggestionRun(placeholderId: string, runId: string, key?: string): void {
  // Snapshot before put() reorders the map. A session event may have moved
  // this send to its native key before the acknowledgement.
  for (const [targetKey, entry] of [...suggestions]) {
    if (key && targetKey !== key) continue;
    if (entry.pendingId === placeholderId) {
      const foreign = entry.runId !== placeholderId && entry.runId !== runId;
      if (foreign) retire(entry.runId);
      put(targetKey, {
        ...entry, runId, pendingId: null,
        status: foreign ? "running" : entry.status,
        text: foreign ? null : entry.text,
      });
    } else if (entry.runId === placeholderId && runId !== placeholderId && !entry.pendingId) {
      put(targetKey, { ...entry, runId });
    }
  }
}
/** A failed local send owns no turn; clear its provisional suggestion state. */
export function abandonPendingPromptSuggestion(key: string, pendingId?: string): void {
  const entry = suggestions.get(key);
  if (!entry?.pendingId || (pendingId && entry.pendingId !== pendingId)) return;
  put(key, { ...entry, status: "error", text: null, dismissed: true, pendingId: null });
}
export function observePromptSuggestion(key: string | undefined, event: EngineEventPayload): void {
  if (!enabled) return;
  if (event.kind !== "session" && event.kind !== "done" && event.kind !== "error" && event.kind !== "prompt_suggestion") return;
  const targetKey = key ?? findRun(event.runId)?.[0];
  if (!targetKey) return;
  migratePromptSuggestionRun(event.runId, targetKey);
  const entry = suggestions.get(targetKey);
  if (!entry || entry.runId !== event.runId) return;
  if (event.kind === "done" && entry.status !== "error") {
    put(targetKey, { ...entry, status: "done" });
  } else if (event.kind === "error") {
    put(targetKey, { ...entry, status: "error", text: null });
  } else if (event.kind === "prompt_suggestion" && entry.status !== "error" && !entry.dismissed) {
    const data = event.data;
    const text = data && typeof data === "object" && "text" in data ? suggestionText(data.text) : null;
    put(targetKey, { ...entry, text });
  }
}
/** 取消 / 失败收敛不依赖消息路由是否仍在，晚到终态不得复活建议。 */
export function invalidatePromptSuggestionRun(runId: string): void {
  for (const [key, entry] of [...suggestions]) {
    if (entry.runId === runId) put(key, { ...entry, status: "error", text: null, dismissed: true });
  }
}
export function dismissPromptSuggestion(key: string): void {
  const entry = suggestions.get(key);
  if (entry && !entry.dismissed) put(key, { ...entry, text: null, dismissed: true });
}
export function getPromptSuggestion(key: string): string | null {
  const entry = suggestions.get(key);
  if (entry?.pendingId && entry.pendingId !== entry.runId) return null;
  return enabled && entry?.status === "done" && !entry.dismissed ? entry.text : null;
}
function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function usePromptSuggestion(key: string): string | null {
  return useSyncExternalStore(subscribe, () => getPromptSuggestion(key), () => null);
}
export function resetPromptSuggestions(): void {
  enabled = false;
  retiredRuns.clear();
  suggestions.clear();
  notify();
}
