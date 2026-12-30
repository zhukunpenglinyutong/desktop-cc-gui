import { vi, type Mock } from "vitest";
import type { PluginManifest } from "@ccgui/plugin-sdk";
import type { PluginContextBackend } from "./context";

// composer.setDraft 的 store 落点由 composer-draft.test.ts 单独覆盖；
// 这里只验证权限门与委派，不拉入 chat store 依赖链。
vi.mock("./composer-draft", () => ({ setActiveComposerDraft: vi.fn() }));
// worktrees.create 的宿主实现（worktree-bridge）依赖 worktree/chat store，
// 这里同样只验证权限门与委派，桥本身由 worktree-bridge.test.ts 覆盖。
vi.mock("./worktree-bridge", () => ({ createPluginWorktree: vi.fn(async () => ({ worktreePath: "/x" })) }));
// sessions.startRun/interruptRun 的宿主实现在 session-run-bridge（依赖聊天管线），
// 这里只验证权限门与委派。
vi.mock("./session-run-bridge", () => ({
  startPluginChatRun: vi.fn(async () => ({ runId: "run-1", sessionId: "sess-1" })),
  interruptPluginChatRun: vi.fn(async () => undefined),
}));

export function fakeStorage(): PluginContextBackend & {
  data: Map<string, unknown>;
  bridgeInvoke: Mock;
  workspaceMetadata: Mock;
  pickDirectory: Mock;
  pickFile: Mock;
  documentStorageGetLocation: Mock;
  documentStorageSelectLocation: Mock;
  documentStorageReadText: Mock;
  documentStorageWriteTextAtomic: Mock;
  documentStorageRemove: Mock;
  documentStorageList: Mock;
} {
  const data = new Map<string, unknown>();
  return {
    data,
    bridgeInvoke: vi.fn(async () => null),
    get: async (id, key) => data.get(`${id}:${key}`) ?? null,
    set: async (id, key, value) => void data.set(`${id}:${key}`, value),
    delete: async (id, key) => void data.delete(`${id}:${key}`),
    workspaceMetadata: vi.fn(async () => ({ id: "workspace-id", path: "C:/work" })),
    pickDirectory: vi.fn(async () => "C:/chosen"),
    pickFile: vi.fn(async () => "C:/chosen/model.model3.json"),
    documentStorageGetLocation: vi.fn(async () => ({
      kind: "data" as const,
      displayPath: "C:/data/plugin-data/test-plugin",
      writable: true,
    })),
    documentStorageSelectLocation: vi.fn(async (_id, kind, customPath) => ({
      kind,
      displayPath: `${customPath ?? "C:/data"}/plugin-data/test-plugin`,
      writable: true,
    })),
    documentStorageReadText: vi.fn(async () => ({ content: "saved", version: "v1" })),
    documentStorageWriteTextAtomic: vi.fn(async () => ({
      status: "written" as const,
      version: "v2",
    })),
    documentStorageRemove: vi.fn(async () => ({ status: "removed" as const })),
    documentStorageList: vi.fn(async () => ["one.txt"]),
  };
}

export function manifest(permissions: string[]): PluginManifest {
  return {
    id: "test-plugin",
    name: "Test",
    version: "1.0.0",
    tier: "js",
    permissions,
  };
}
