import { beforeEach, describe, expect, it, vi } from "vitest";

/** The transport is the only backend edge this module has. */
const { invoke, listen, platform } = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(async (..._args: unknown[]) => () => {}),
  platform: { isWeb: false },
}));
vi.mock("./transport", () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  listen: (...args: unknown[]) => listen(...args),
  get isWeb() { return platform.isWeb; },
  webToken: null,
  serverVersion: async () => null,
}));

/** Only the fields under test; the rest of the shape is irrelevant here. */
const settings = (over: Record<string, unknown>) =>
  ({ theme: "system", ...over }) as never;

/** Fresh module per case: the cache is module state. */
let ipc: (typeof import("./ipc"))["ipc"];
beforeEach(async () => {
  invoke.mockReset();
  platform.isWeb = false;
  vi.resetModules();
  ({ ipc } = await import("./ipc"));
});

it("lists engines again when the backend finds more CLI dirs", async () => {
  const { CLI_CONFIG_CHANGED_EVENT } = await import("@/features/settings/providers");
  const target = new EventTarget();
  vi.stubGlobal("window", target);
  try {
    const refreshed = vi.fn();
    target.addEventListener(CLI_CONFIG_CHANGED_EVENT, refreshed);
    const call = listen.mock.calls.findLast(([name]) => name === "engine://search-paths-changed");
    (call?.[1] as () => void)();
    expect(refreshed).toHaveBeenCalledTimes(1);
  } finally {
    vi.unstubAllGlobals();
  }
});

describe("app settings cache", () => {
  it.each([
    ["start", () => ipc.webRelayStart("https://relay.example", "test-key")],
    ["stop", () => ipc.webRelayStop()],
    ["unattended", () => ipc.webRelayUnattended(false)],
  ] as const)("refreshes the persisted snapshot after relay %s", async (_, change) => {
    const persisted = settings({ webRelayUrl: "https://relay.example", webRelayUnattended: false });
    invoke.mockResolvedValueOnce(settings({ webRelayUnattended: true }))
      .mockResolvedValueOnce({ connected: true })
      .mockResolvedValueOnce(persisted);
    await ipc.getAppSettings();
    await change();
    expect(await ipc.getAppSettings()).toBe(persisted);
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it("re-reads committed edits after a backend warning even before the change event", async () => {
    const before = settings({ theme: "dark" });
    const persisted = settings({ theme: "light" });
    invoke.mockResolvedValueOnce(before)
      .mockRejectedValueOnce(new Error("discarded invalid path"))
      .mockResolvedValueOnce(persisted);
    await ipc.getAppSettings();
    await expect(ipc.updateAppSettings(persisted)).rejects.toThrow("discarded invalid path");
    expect(await ipc.getAppSettings()).toBe(persisted);
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it("an older failed read cannot evict the result of an explicit refresh", async () => {
    const old = Promise.withResolvers<never>();
    invoke.mockReturnValueOnce(old.promise).mockResolvedValueOnce(settings({ theme: "dark" }));
    const original = ipc.getAppSettings();
    const fresh = await ipc.refreshAppSettings();
    old.reject(new Error("old failure"));
    await expect(original).rejects.toThrow("old failure");
    expect(await ipc.getAppSettings()).toBe(fresh);
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it.each(["webAccessRotateToken", "rotateWebPairKey"] as const)(
    "%s invalidates the old snapshot before any delayed change event",
    async (rotate) => {
      invoke.mockResolvedValueOnce(settings({ theme: "dark" }))
        .mockResolvedValueOnce("rotated")
        .mockResolvedValueOnce(settings({ theme: "light" }));
      await ipc.getAppSettings();
      await expect(ipc[rotate]()).resolves.toBe("rotated");
      await expect(ipc.getAppSettings()).resolves.toMatchObject({ theme: "light" });
      expect(invoke).toHaveBeenCalledTimes(3);
    },
  );

  it("serves repeat reads from a single backend call", async () => {
    invoke.mockResolvedValue(settings({ theme: "dark" }));
    await ipc.getAppSettings();
    await ipc.getAppSettings();
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("re-reads settings the backend rotated on its own", async () => {
    invoke.mockResolvedValueOnce(settings({ webAuthKey: "AAAA2222" }));
    await ipc.getAppSettings();
    invoke.mockResolvedValueOnce(settings({ webAuthKey: "BBBB3333" }));
    await expect(ipc.refreshAppSettings()).resolves.toMatchObject({
      webAuthKey: "BBBB3333",
    });
    // The fresh copy is what later reads — and later writes — see.
    await expect(ipc.getAppSettings()).resolves.toMatchObject({
      webAuthKey: "BBBB3333",
    });
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("re-reads after a write instead of trusting what was sent", async () => {
    invoke.mockResolvedValueOnce(settings({ webAuthKey: "OLDKEY22" }));
    const before = await ipc.getAppSettings();
    // A write answers with nothing (the command's contract); the next read
    // must hit the backend, never carry the written object.
    invoke.mockResolvedValueOnce(undefined);
    await ipc.updateAppSettings({ ...before, webAuthKey: null } as never);
    invoke.mockResolvedValueOnce(settings({ webAuthKey: "NEWKEY33" }));
    await expect(ipc.getAppSettings()).resolves.toMatchObject({
      webAuthKey: "NEWKEY33",
    });
    expect(invoke.mock.calls.map((call) => call[0])).toEqual([
      "get_app_settings",
      "update_app_settings",
      "get_app_settings",
    ]);
  });
});

it("forwards the exact reviewed file list and branch to git_commit", async () => {
  const expected = { branch: "topic", files: ["docs/说明.md", "a.ts"] };
  invoke.mockResolvedValueOnce("sha");
  await expect(ipc.gitCommit("/repo", "update", expected)).resolves.toBe("sha");
  expect(invoke).toHaveBeenCalledExactlyOnceWith("git_commit", { path: "/repo", message: "update", expected });
});

it("opts into a directory review when Git cannot provide a complete status", async () => {
  invoke.mockResolvedValueOnce({ revision: "directory" });
  await expect(ipc.gitWorktreeRemovalStatus("/repo", "/review")).resolves.toEqual({ revision: "directory" });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("git_worktree_removal_status", {
    repoPath: "/repo", worktreePath: "/review", allowDirectoryReview: true,
  });
});

it("sends the reviewed revision with explicit force and registration flags", async () => {
  await ipc.gitWorktreeRemove("/repo", "/review", null, false, { reviewedRevision: "directory", force: true, expectUnregistered: true });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("git_worktree_remove", {
    repoPath: "/repo", worktreePath: "/review", branch: null, deleteBranch: false,
    reviewedRevision: "directory", force: true, expectUnregistered: true,
  });
});

describe("git tree batch", () => {
  it("sends all directory levels through one command and preserves the response", async () => {
    const levels = [{ path: "C:/workspace", files: ["src"], directories: ["src"] }];
    const result = { repositories: [], fileColors: { "C:/workspace": { src: "modified" } } };
    invoke.mockResolvedValue(result);
    await expect(ipc.gitTreeStatus(levels)).resolves.toBe(result);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("git_tree_status", { levels });
  });
});

describe("ordered persistence commands", () => {
  async function expectCommittedInCallOrder(
    operations: { invoke: () => Promise<unknown>; command: string }[],
  ) {
    const releaseFirst = Promise.withResolvers<void>();
    const committed: string[] = [];
    invoke.mockImplementation(async (command: string) => {
      if (command === operations[0].command) await releaseFirst.promise;
      committed.push(command);
    });

    const pending = operations.map((operation) => operation.invoke());
    try {
      // The first command is in flight. A later write must not enter native
      // dispatch and commit while that older command is still blocked.
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
      await Promise.resolve();
      expect(invoke).toHaveBeenCalledTimes(1);
      releaseFirst.resolve();
      await Promise.all(pending);
      expect(committed).toEqual(operations.map((operation) => operation.command));
    } finally {
      releaseFirst.resolve();
    }
  }

  it("never sends local execution permissions over the web bridge", async () => {
    platform.isWeb = true;
    await expect(ipc.preparePiWorkspaceTrust("id", "/ws")).rejects.toThrow();
    await expect(ipc.getPiWorkspaceTrust("id", "/ws")).rejects.toThrow();
    await expect(ipc.setPiWorkspaceTrust("id", "/ws", true, { root: "/ws", directoryId: "original" })).rejects.toThrow();
    await expect(ipc.getOmpWorkspaceExtensions()).rejects.toThrow();
    await expect(ipc.setOmpWorkspaceExtensions(false)).rejects.toThrow();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("waits for a pending permission change before reading a reopened menu or settings page", async () => {
    await expectCommittedInCallOrder([
      { invoke: () => ipc.setPiWorkspaceTrust("id", "/ws", true, { root: "/ws", directoryId: "original" }), command: "set_pi_workspace_trust" },
      { invoke: () => ipc.getPiWorkspaceTrust("id", "/ws"), command: "get_pi_workspace_trust" },
    ]);
    invoke.mockReset();
    await expectCommittedInCallOrder([
      { invoke: () => ipc.setOmpWorkspaceExtensions(false), command: "set_omp_workspace_extensions" },
      { invoke: () => ipc.getOmpWorkspaceExtensions(), command: "get_omp_workspace_extensions" },
    ]);
  });

  it("keeps same-key plugin writes behind an older in-flight write", async () => {
    await expectCommittedInCallOrder([
      { invoke: () => ipc.pluginStorageSet("plugin", "key", "old"), command: "plugin_storage_set" },
      { invoke: () => ipc.pluginStorageDelete("plugin", "key"), command: "plugin_storage_delete" },
      { invoke: () => ipc.pluginStorageSet("plugin", "key", "new"), command: "plugin_storage_set" },
    ]);
  });

  it("persists consecutive effort choices in selection order", async () => {
    await expectCommittedInCallOrder([
      { invoke: () => ipc.rememberSessionEffort("omp", "s1", "low"), command: "remember_session_effort" },
      { invoke: () => ipc.rememberSessionEffort("omp", "s1", "high"), command: "remember_session_effort" },
    ]);
  });

  it("isolates independent keys and recovers after a rejected write", async () => {
    const releaseKeyA = Promise.withResolvers<void>();
    invoke.mockImplementation(async (command: string, args?: { key?: string; value?: unknown }) => {
      if (command === "plugin_storage_set" && args?.key === "a" && args?.value === "first") {
        await releaseKeyA.promise;
        throw new Error("disk busy");
      }
    });

    const firstA = ipc.pluginStorageSet("plugin", "a", "first");
    const secondA = ipc.pluginStorageSet("plugin", "a", "second");
    await expect(ipc.pluginStorageSet("plugin", "b", "parallel")).resolves.toBeUndefined();
    expect(invoke).toHaveBeenCalledTimes(2);

    releaseKeyA.resolve();
    await expect(firstA).rejects.toThrow("disk busy");
    await expect(secondA).resolves.toBeUndefined();
    expect(invoke).toHaveBeenCalledTimes(3);
  });
});
