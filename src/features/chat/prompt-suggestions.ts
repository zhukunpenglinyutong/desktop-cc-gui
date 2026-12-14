import { useSyncExternalStore } from "react";
import type { EngineEventPayload } from "@/lib/events";

const MAX_SESSIONS = 128;
const MAX_TEXT_CHARS = 1000;
interface SuggestionState {
  runId: string;
  status: "running" | "done" | "error";
  text: string | null;
  dismissed: boolean;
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
  const text = value.trim();
  return text && [...text].length <= MAX_TEXT_CHARS && !/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/u.test(text) ? text : null;
}

/** 只在内存保留当前回合的预测，不写入会话、输入历史或 localStorage。 */
export function setPromptSuggestionsEnabled(value: boolean): void {
  if (enabled === value) return;
  enabled = value;
  suggestions.clear();
  notify();
}
/** 重复 launch 幂等；只有原生后台任务重开回合时才显式重置同一 run。 */
export function beginPromptSuggestionTurn(key: string, runId: string, restarted = false): void {
  if (!enabled || (!restarted && suggestions.get(key)?.runId === runId)) return;
  put(key, { runId, status: "running", text: null, dismissed: false });
}
export function bindPromptSuggestionRun(placeholderId: string, runId: string): void {
  if (placeholderId === runId) return;
  for (const [key, entry] of [...suggestions]) {
    if (entry.runId === placeholderId) put(key, { ...entry, runId });
  }
}
export function observePromptSuggestion(key: string, event: EngineEventPayload): void {
  if (!enabled) return;
  let entry = suggestions.get(key);
  if (!entry) {
    // 首次发送的临时键在原生 session id 到达时迁移，绝不覆盖该会话的新回合。
    for (const [oldKey, candidate] of suggestions) {
      if (candidate.runId !== event.runId) continue;
      suggestions.delete(oldKey);
      entry = candidate;
      break;
    }
  }
  if (!entry || entry.runId !== event.runId) return;
  if (event.kind === "done" && entry.status !== "error") {
    put(key, { ...entry, status: "done" });
  } else if (event.kind === "error") {
    put(key, { ...entry, status: "error", text: null });
  } else if (event.kind === "prompt_suggestion" && entry.status !== "error" && !entry.dismissed) {
    const data = event.data;
    const text = data && typeof data === "object" && "text" in data ? suggestionText(data.text) : null;
    put(key, { ...entry, text });
  } else if (!suggestions.has(key)) {
    put(key, entry);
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
