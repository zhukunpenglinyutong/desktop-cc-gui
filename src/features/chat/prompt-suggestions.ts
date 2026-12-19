import { useSyncExternalStore } from "react";
import type { EngineEventPayload } from "@/lib/events";

const MAX_SESSIONS = 128;
const MAX_TEXT_CHARS = 1000;
interface SuggestionState {
  runId: string;
  status: "running" | "done" | "error";
  text: string | null;
  dismissed: boolean;
  /** The local send has not returned its real run id yet. A resumed event may
   * arrive first; preserve the user's dismissal until the send receipt binds. */
  pendingBind: boolean;
}
const suggestions = new Map<string, SuggestionState>();
const listeners = new Set<() => void>();
let enabled = false;

function notify(): void { for (const listener of listeners) listener(); }
function put(key: string, value: SuggestionState): void {
  suggestions.delete(key);
  suggestions.set(key, value);
  if (suggestions.size > MAX_SESSIONS) suggestions.delete(suggestions.keys().next().value!);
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

/** 只在内存保留当前回合的预测，不写入会话、输入历史或 localStorage。 */
export function setPromptSuggestionsEnabled(value: boolean): void {
  if (enabled === value) return;
  enabled = value;
  suggestions.clear();
  notify();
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
  if (!resumed && sameRun && current?.pendingBind === pending) return;
  // `turn_resumed` can precede the local send receipt. In that window the
  // entry still belongs to this send's placeholder, so keep its dismissal;
  // a genuinely foreign run id starts clean.
  const pendingBind = pending || (resumed && !!current?.pendingBind);
  const dismissed = resumed && current && (sameRun || current.pendingBind)
    ? current.dismissed
    : false;
  put(key, { runId, status: "running", text: null, dismissed, pendingBind });
}
export function bindPromptSuggestionRun(placeholderId: string, runId: string, key?: string): void {
  const targets = key
    ? (suggestions.get(key) ? [[key, suggestions.get(key)!] as [string, SuggestionState]] : [])
    : [...suggestions].filter(([, entry]) => entry.runId === placeholderId);
  for (const [targetKey, entry] of targets) {
    if (
      entry.pendingBind &&
      (entry.runId === placeholderId || entry.runId === runId)
    ) {
      put(targetKey, { ...entry, runId, pendingBind: false });
    } else if (entry.runId === placeholderId) {
      put(targetKey, { ...entry, runId });
    }
  }
}
/** A failed local send owns no turn; clear its provisional suggestion state. */
export function abandonPendingPromptSuggestion(key: string): void {
  const entry = suggestions.get(key);
  if (!entry?.pendingBind) return;
  put(key, { ...entry, status: "error", text: null, dismissed: true, pendingBind: false });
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
  suggestions.clear();
  notify();
}
