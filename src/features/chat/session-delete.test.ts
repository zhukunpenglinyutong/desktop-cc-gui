import { beforeEach, describe, expect, it, vi } from "vitest";
import { registerSessionSource } from "@/features/plugins/runtime/session-source";
import {
  deleteRemoteSessionSource,
  REMOTE_SESSION_PATH_UNAVAILABLE,
  resolveRemoteDeletePath,
} from "./session-delete";

const mocks = vi.hoisted(() => ({
  deleteRemoteSession: vi.fn(async () => {}),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: { deleteRemoteSession: mocks.deleteRemoteSession },
}));

const target = {
  engine: "codex",
  sessionId: "shared-id",
  workspacePath: "//wsl.localhost/Ubuntu/ws",
  remote: true,
  remotePath: undefined,
};

const row = (overrides: Record<string, unknown> = {}) => ({
  engine: "codex",
  sessionId: "shared-id",
  workspacePath: "//wsl.localhost/Ubuntu/ws",
  title: "remote",
  remotePath: "/home/u/.codex/shared-id.jsonl",
  ...overrides,
});

describe("remote session delete resolution", () => {
  beforeEach(() => {
    mocks.deleteRemoteSession.mockClear();
  });

  it("refetches the exact remote identity when remotePath is not available yet", async () => {
    const dispose = registerSessionSource("test-refresh", "main", async () => [
      row({ workspacePath: "//wsl.localhost/Ubuntu/other" }),
      row(),
    ]);
    try {
      expect(await resolveRemoteDeletePath(target)).toBe(
        "/home/u/.codex/shared-id.jsonl",
      );
      await deleteRemoteSessionSource(target);
      expect(mocks.deleteRemoteSession).toHaveBeenCalledWith(
        target.workspacePath,
        target.engine,
        target.sessionId,
        "/home/u/.codex/shared-id.jsonl",
      );
    } finally {
      dispose();
    }
  });

  it("stops without a local fallback when the delayed source still has no path", async () => {
    const dispose = registerSessionSource("test-missing", "main", async () => [
      row({ remotePath: undefined }),
    ]);
    try {
      await expect(resolveRemoteDeletePath(target)).rejects.toThrow(
        REMOTE_SESSION_PATH_UNAVAILABLE,
      );
      await expect(deleteRemoteSessionSource(target)).rejects.toThrow(
        REMOTE_SESSION_PATH_UNAVAILABLE,
      );
      expect(mocks.deleteRemoteSession).not.toHaveBeenCalled();
    } finally {
      dispose();
    }
  });
});
