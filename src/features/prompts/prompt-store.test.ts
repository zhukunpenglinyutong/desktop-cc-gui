import { afterEach, expect, it, vi } from "vitest";
import type { CustomPromptEntry } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { createPrompt, prunePrompts, subscribePromptsChanged, usePromptStore } from "./prompt-store";

const entry: CustomPromptEntry = { name: "one", path: "/ws/one.md", content: "你好", scope: "workspace" };
const list = vi.hoisted(() => vi.fn<() => Promise<CustomPromptEntry[]>>());
vi.mock("@/lib/ipc", () => ({
  ipc: { listPrompts: list, createPrompt: async () => entry, removeWorkspace: async () => {}, listWorkspaces: async () => [] },
}));
vi.mock("@/lib/events", () => ({}));

afterEach(() => {
  list.mockReset();
  prunePrompts("/ws");
});

it("removes a workspace's pending read and isolates its replacement at the same path", async () => {
  const old = Promise.withResolvers<CustomPromptEntry[]>();
  list.mockReturnValueOnce(old.promise).mockResolvedValueOnce([entry]);
  useChatStore.setState({
    workspaces: [{ id: "id", path: "/ws", name: "ws", lastOpenedAt: null, sortOrder: null, groupId: null }],
  });
  const { refresh } = usePromptStore.getState();
  const first = refresh("/ws");
  await useChatStore.getState().removeWorkspace("id");
  expect(usePromptStore.getState().byRoot["/ws"]).toBeUndefined();
  const next = refresh("/ws");
  expect(list).toHaveBeenCalledTimes(2);
  await next;
  old.resolve([]);
  await first;
  expect(usePromptStore.getState().byRoot["/ws"].entries).toEqual([entry]);
});

it("shares a reentrant read and refreshes exactly once after a prompt mutation", async () => {
  const updated = Promise.withResolvers<CustomPromptEntry[]>();
  list.mockResolvedValueOnce([]).mockReturnValueOnce(updated.promise);
  const { ensure, refresh } = usePromptStore.getState();
  let joined: Promise<void> | undefined;
  const unsubscribe = usePromptStore.subscribe(({ byRoot }) => {
    if (byRoot["/ws"]?.status === "loading") joined = refresh("/ws");
  });
  const loading = ensure("/ws");
  unsubscribe();
  expect(joined).toBe(loading);
  await loading;
  await ensure("/ws");
  expect(list).toHaveBeenCalledTimes(1);
  const changed = vi.fn();
  const stop = subscribePromptsChanged(changed);
  const saved = createPrompt("/ws", "workspace", entry);
  await Promise.resolve();
  stop();
  expect(changed).toHaveBeenCalledExactlyOnceWith("/ws");
  expect(list).toHaveBeenCalledTimes(2);
  expect(usePromptStore.getState().byRoot["/ws"].entries).toEqual([]);
  updated.resolve([entry]);
  await expect(saved).resolves.toBe(entry);
  expect(usePromptStore.getState().byRoot["/ws"].entries).toEqual([entry]);
});
