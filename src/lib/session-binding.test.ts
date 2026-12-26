import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke, platform } = vi.hoisted(() => ({
  invoke: vi.fn(),
  platform: { isWeb: false },
}));

vi.mock("./transport", () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  listen: vi.fn(async () => () => {}),
  get isWeb() {
    return platform.isWeb;
  },
  webToken: null,
  serverVersion: async () => null,
}));

let ipc: (typeof import("./ipc"))["ipc"];

beforeEach(async () => {
  invoke.mockReset();
  platform.isWeb = false;
  vi.resetModules();
  ({ ipc } = await import("./ipc"));
});

describe("first session provider binding", () => {
  it("sends the expected owner even when clearing the saved selector", async () => {
    invoke.mockResolvedValue(undefined);
    await ipc.rememberSessionModel("codex", "s", "", "A");
    expect(invoke).toHaveBeenCalledExactlyOnceWith("remember_session_model", {
      engine: "codex", sessionId: "s", model: "", providerId: "A",
    });
  });

  it("passes the insert-only contract and preserves the boolean result", async () => {
    invoke.mockResolvedValueOnce(true).mockResolvedValueOnce(false);

    await expect(ipc.bindSessionProviderIfAbsent("claude", "s1", "chan-a", "chan-a/model"))
      .resolves.toBe(true);
    await expect(ipc.bindSessionProviderIfAbsent("claude", "s1", "chan-b", "chan-b/model"))
      .resolves.toBe(false);

    expect(invoke.mock.calls).toEqual([
      ["bind_session_provider_if_absent", {
        engine: "claude",
        sessionId: "s1",
        providerId: "chan-a",
        model: "chan-a/model",
      }],
      ["bind_session_provider_if_absent", {
        engine: "claude",
        sessionId: "s1",
        providerId: "chan-b",
        model: "chan-b/model",
      }],
    ]);
  });

  it("represents an absent initial model as null", async () => {
    invoke.mockResolvedValue(true);

    await ipc.bindSessionProviderIfAbsent("claude", "s1", "chan-a", null);

    expect(invoke).toHaveBeenCalledExactlyOnceWith("bind_session_provider_if_absent", {
      engine: "claude",
      sessionId: "s1",
      providerId: "chan-a",
      model: null,
    });
  });

  it("keeps an explicit provider switch on the existing overwrite command", async () => {
    invoke.mockResolvedValue(undefined);

    await ipc.rememberSessionProvider("claude", "s1", "chan-b", true);

    expect(invoke).toHaveBeenCalledExactlyOnceWith("remember_session_provider", {
      engine: "claude",
      sessionId: "s1",
      providerId: "chan-b",
      resetModel: true,
    });
  });

  it("uses identical command arguments through native and web transports", async () => {
    const calls: unknown[][] = [];
    invoke.mockImplementation(async (...args: unknown[]) => {
      calls.push(args);
      return true;
    });

    for (const isWeb of [false, true]) {
      platform.isWeb = isWeb;
      vi.resetModules();
      ({ ipc } = await import("./ipc"));
      await ipc.bindSessionProviderIfAbsent("omp", "session-1", "provider-b", "model-b");
    }

    expect(calls).toEqual([
      ["bind_session_provider_if_absent", {
        engine: "omp",
        sessionId: "session-1",
        providerId: "provider-b",
        model: "model-b",
      }],
      ["bind_session_provider_if_absent", {
        engine: "omp",
        sessionId: "session-1",
        providerId: "provider-b",
        model: "model-b",
      }],
    ]);
  });
});
