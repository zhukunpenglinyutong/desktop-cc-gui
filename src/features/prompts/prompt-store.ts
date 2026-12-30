/**
 * Custom prompts: markdown files with `---` frontmatter (description,
 * argument-hint) that the composer `!` menu inserts into the input and the
 * settings page manages. Workspace scope lives under
 * `<root>/.ccgui/prompts/`, global scope under `~/.ccgui-next/prompts/`.
 *
 * Mutations refresh the root immediately and broadcast PROMPTS_CHANGED_EVENT.
 */

import { ipc, type CustomPromptEntry, type PromptScope } from "@/lib/ipc";
import { createRootCacheStore } from "@/components/application/ai-chat/create-root-cache-store";

/** Broadcast after any prompt mutation; detail carries the workspace root. */
export const PROMPTS_CHANGED_EVENT = "ccgui-next:prompts-changed";

/** Subscribe to prompt mutations; `root` is the affected workspace root,
 *  null when the event carries none. Returns the unlisten fn. */
export function subscribePromptsChanged(
  listener: (root: string | null) => void,
): () => void {
  const handler = (event: Event) => {
    const detail = (event as CustomEvent<{ root?: string }>).detail;
    listener(detail?.root ?? null);
  };
  window.addEventListener(PROMPTS_CHANGED_EVENT, handler);
  return () => window.removeEventListener(PROMPTS_CHANGED_EVENT, handler);
}

function notifyPromptsChanged(root: string): void {
  window.dispatchEvent(new CustomEvent(PROMPTS_CHANGED_EVENT, { detail: { root } }));
}

export const { useStore: usePromptStore, prune: prunePrompts } =
  createRootCacheStore<CustomPromptEntry>({
    fetch: (root) => ipc.listPrompts(root),
    ttlMs: 60_000,
  });

export interface PromptInput {
  name: string;
  description?: string;
  argumentHint?: string;
  content: string;
}
export type PromptUpdates = Partial<PromptInput>;

// CRUD helpers — dispatch before refreshing so subscribers' refreshes join
// the in-flight fetch below instead of firing a second one.

export async function createPrompt(
  root: string,
  scope: PromptScope,
  input: PromptInput,
): Promise<CustomPromptEntry> {
  const entry = await ipc.createPrompt(root, scope, input);
  notifyPromptsChanged(root);
  await usePromptStore.getState().refresh(root);
  return entry;
}

export async function updatePrompt(
  root: string,
  promptPath: string,
  updates: PromptUpdates,
): Promise<CustomPromptEntry> {
  const entry = await ipc.updatePrompt(root, promptPath, updates);
  notifyPromptsChanged(root);
  await usePromptStore.getState().refresh(root);
  return entry;
}

export async function deletePrompt(root: string, promptPath: string): Promise<void> {
  await ipc.deletePrompt(root, promptPath);
  notifyPromptsChanged(root);
  await usePromptStore.getState().refresh(root);
}

export async function movePrompt(
  root: string,
  promptPath: string,
  scope: PromptScope,
): Promise<CustomPromptEntry> {
  const entry = await ipc.movePrompt(root, promptPath, scope);
  notifyPromptsChanged(root);
  await usePromptStore.getState().refresh(root);
  return entry;
}

// Mutations from any surface revalidate the affected root's cache (every
// cached root when the event carries none).
subscribePromptsChanged((root) => {
  if (root) {
    void usePromptStore.getState().refresh(root);
    return;
  }
  const { byRoot, refresh } = usePromptStore.getState();
  for (const key of Object.keys(byRoot)) void refresh(key);
});

/** `!` picker filter: case-insensitive substring over name, description,
 *  and content, keeping the backend's order. */
export function matchPrompts(
  entries: CustomPromptEntry[],
  query: string,
): CustomPromptEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return entries;
  return entries.filter(
    (entry) =>
      entry.name.toLowerCase().includes(q) ||
      (entry.description ?? "").toLowerCase().includes(q) ||
      entry.content.toLowerCase().includes(q),
  );
}
