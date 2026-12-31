import { act, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  cliVersionStatus: vi.fn(),
  cliUpdate: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc: mocks }));

import type { CliVersionStatus, ExpectedUpdate, UpdateResult } from "@/lib/ipc";
import { CLI_CONFIG_CHANGED_EVENT, ENGINE_IDS, type EngineId } from "./providers";
import { refreshCliPath, refreshCodexPath, useCliVersionStatus, type CliVersionStatusView } from "./useCliVersionStatus";

// React 18's act() requires this flag to be set by the test environment.
declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function versionStatus(engine: EngineId, over: Partial<CliVersionStatus> = {}): CliVersionStatus {
  return {
    engine,
    installed: true,
    localVersion: "2.1.228 (Claude Code)",
    latestVersion: "2.1.267",
    updateAvailable: true,
    updateKind: "native",
    ...over,
  };
}

/** Renders the hook and captures its latest value. */
function Probe({ engine, capture }: { engine: EngineId; capture: (v: CliVersionStatusView) => void }) {
  const value = useCliVersionStatus(engine);
  useEffect(() => {
    capture(value);
  });
  return null;
}

// The store is module-level session state keyed by engine: each test uses
// its own engine so it starts cold without resetting the module.
describe("useCliVersionStatus session store", () => {
  let container: HTMLDivElement;
  let root: Root | null;
  let latest: CliVersionStatusView;
  const capture = (v: CliVersionStatusView) => {
    latest = v;
  };

  beforeEach(() => {
    mocks.cliVersionStatus.mockReset();
    mocks.cliUpdate.mockReset();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = null;
  });

  afterEach(async () => {
    if (root) {
      const current = root;
      await act(async () => current.unmount());
    }
    container.remove();
  });

  async function render(engine: EngineId) {
    const nextRoot = createRoot(container);
    root = nextRoot;
    await act(async () => {
      nextRoot.render(<Probe engine={engine} capture={capture} />);
    });
  }

  it("dedupes concurrent consumers into one probe", async () => {
    const pending = Promise.withResolvers<CliVersionStatus>();
    mocks.cliVersionStatus.mockReturnValue(pending.promise);
    const twoConsumers = createRoot(container);
    root = twoConsumers;
    await act(async () => {
      twoConsumers.render(
        <>
          <Probe engine="codex" capture={capture} />
          <Probe engine="codex" capture={capture} />
        </>,
      );
    });
    expect(mocks.cliVersionStatus).toHaveBeenCalledTimes(1);
    expect(mocks.cliVersionStatus).toHaveBeenCalledWith("codex");
    expect(latest.loading).toBe(true);
    await act(async () => pending.resolve(versionStatus("codex")));
  });

  it("a late result from an old install cannot replace the new Codex executable", async () => {
    const old = Promise.withResolvers<CliVersionStatus>();
    const next = versionStatus("codex", { executablePath: "/new/codex.exe" });
    mocks.cliVersionStatus.mockReturnValueOnce(old.promise).mockResolvedValueOnce(next);
    await render("codex");
    await act(async () => refreshCodexPath());
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("codex", true);
    expect(latest.status).toBe(next);
    await act(async () => old.resolve(versionStatus("codex", { executablePath: "/old/codex.exe" })));
    expect(latest.status).toBe(next);
    expect(latest.loading).toBe(false);
  });

  it("repaints the cached status instantly on remount, soft-refreshing behind it", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("claude"));
    await render("claude");
    expect(latest.status?.localVersion).toBe("2.1.228 (Claude Code)");
    const firstRoot = root!;
    await act(async () => firstRoot.unmount());
    root = null;

    // Second mount: the soft refresh is held pending…
    const secondProbe = Promise.withResolvers<CliVersionStatus>();
    mocks.cliVersionStatus.mockReturnValue(secondProbe.promise);
    await render("claude");
    // …but the cached status paints synchronously.
    expect(latest.status?.localVersion).toBe("2.1.228 (Claude Code)");
    expect(latest.loading).toBe(true);

    await act(async () => {
      secondProbe.resolve(
        versionStatus("claude", { localVersion: "2.1.229 (Claude Code)", updateAvailable: false }),
      );
    });
    expect(latest.status?.localVersion).toBe("2.1.229 (Claude Code)");
    expect(latest.loading).toBe(false);
  });

  const expected: ExpectedUpdate = {
    kind: "npm", action: "update", selectedPath: "/bin/cli", targetVersion: "2.1.267",
    willStopIdle: false, command: ["npm", "install", "pkg@2.1.267"],
  };
  const verified: UpdateResult = { ok: true, version: "2.1.267", executablePath: "/bin/cli" };

  it.each(ENGINE_IDS)("refreshes the engine picker after a manual %s rescan, never on mount", async (engine) => {
    const changed = vi.fn();
    window.addEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
    try {
      mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine));
      await render(engine);
      expect(changed).not.toHaveBeenCalled();
      await act(async () => latest.refresh());
      expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith(engine, true);
      expect(changed).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
    }
  });

  it.each(["success", "failure"])("ignores late A %s after B without invalidating other engines", async (outcome) => {
    const old = Promise.withResolvers<CliVersionStatus>();
    const fresh = Promise.withResolvers<CliVersionStatus>();
    const b = versionStatus("pi", { executablePath: "/B/pi", localVersion: "2.0.0" });
    const other = versionStatus("kimi", { executablePath: "/A/kimi" });
    let kimi!: CliVersionStatusView;
    mocks.cliVersionStatus.mockReturnValueOnce(old.promise).mockResolvedValueOnce(other)
      .mockReturnValueOnce(fresh.promise);
    root = createRoot(container);
    const consumers = <>
      <Probe engine="pi" capture={capture} />
      <Probe engine="kimi" capture={(view) => { kimi = view; }} />
    </>;
    await act(async () => root!.render(<>{consumers}{null}</>));
    await act(async () => {
      void refreshCliPath("pi");
      root!.render(<>{consumers}<Probe engine="pi" capture={capture} /></>);
    });
    expect(latest.status).toBeNull();
    expect(latest.loading).toBe(true);
    expect(mocks.cliVersionStatus.mock.calls).toEqual([["pi"], ["kimi"], ["pi", true]]);
    await act(async () => fresh.resolve(b));
    await act(async () => {
      if (outcome === "failure") old.reject(new Error("obsolete"));
      else old.resolve(versionStatus("pi", { executablePath: "/A/pi" }));
    });
    expect(latest.status).toBe(b);
    expect(latest.error).toBeNull();
    expect(latest.loading).toBe(false);
    expect(kimi.status).toBe(other);
  });

  it("clears the path during installation and lets the installer do the only rescan", async () => {
    const pending = Promise.withResolvers<UpdateResult>();
    mocks.cliVersionStatus.mockResolvedValueOnce(versionStatus("grok", { executablePath: "/A" }))
      .mockResolvedValueOnce(versionStatus("grok", { executablePath: "/B" }));
    mocks.cliUpdate.mockReturnValue(pending.promise);
    await render("grok");
    let done!: Promise<void>;
    await act(async () => { done = latest.update("install", expected); });
    await act(async () => refreshCliPath("grok"));
    expect(latest.status).toBeNull();
    expect(mocks.cliVersionStatus).toHaveBeenCalledOnce();
    await act(async () => { pending.resolve(verified); await done; });
    expect(latest.status?.executablePath).toBe("/B");
    expect(mocks.cliVersionStatus.mock.calls).toEqual([["grok"], ["grok", true]]);
  });

  it("invalidates a scheduled refresh before it can launch a probe during installation", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("pi"));
    const pending = Promise.withResolvers<typeof verified>();
    mocks.cliUpdate.mockReturnValue(pending.promise);
    await render("pi");
    let done!: Promise<void>;
    await act(async () => {
      latest.refresh();
      done = latest.update("install", expected);
    });
    const during = mocks.cliVersionStatus.mock.calls.length;
    await act(async () => { pending.resolve(verified); await done; });
    expect(during).toBe(1);
    expect(mocks.cliVersionStatus).toHaveBeenCalledTimes(2);
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("pi", true);
  });

  it.each(["kimi", "pi", "opencode", "omp", "dsh", "codex", "claude"] as const)(
    "forces fresh path resolution after a successful %s attempt", async (engine) => {
      mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine));
      mocks.cliUpdate.mockResolvedValue(verified);
      await render(engine);
      await act(async () => latest.update("run-1", expected));
      expect(mocks.cliUpdate).toHaveBeenCalledWith(engine, "run-1", expected, undefined);
      expect(mocks.cliVersionStatus).toHaveBeenCalledTimes(2);
      expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith(engine, true);
      expect(latest.updating).toBe(false);
      expect(latest.error).toBeNull();
    },
  );

  it("preserves both failure codes across refresh errors and later successful probes", async () => {
    const failure = "CLI_INSTALL_FAILED\nOPENCODE_RESTORE_FAILED";
    mocks.cliVersionStatus.mockResolvedValueOnce(versionStatus("opencode"))
      .mockRejectedValueOnce(new Error("probe failed")).mockResolvedValue(versionStatus("opencode"));
    mocks.cliUpdate.mockRejectedValue(new Error(failure));
    await render("opencode");
    await act(async () => {
      await expect(latest.update("run-2", expected)).rejects.toThrow(failure);
    });
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("opencode", true);
    expect(latest.error).toBe(failure);
    expect(latest.status).toBeNull();
    expect(latest.updating).toBe(false);
    await act(async () => latest.refresh());
    expect(latest.status?.installed).toBe(true);
    expect(latest.error).toBe(failure);
    mocks.cliUpdate.mockResolvedValueOnce(verified);
    await act(async () => latest.update("retry", expected));
    expect(latest.error).toBeNull();
  });

  it("waits for the backend and supersedes a stale non-Codex probe even after cancellation", async () => {
    const old = Promise.withResolvers<CliVersionStatus>();
    const pending = Promise.withResolvers<never>();
    const fresh = versionStatus("claude", { executablePath: "/new/claude" });
    mocks.cliVersionStatus.mockReturnValueOnce(old.promise).mockResolvedValue(fresh);
    mocks.cliUpdate.mockReturnValueOnce(pending.promise);
    await render("claude");
    const tab = { id: "tab", instanceId: "instance" };
    const native = { ...expected, kind: "native" as const };
    let done!: Promise<void>;
    await act(async () => {
      done = latest.update("visible", native, tab);
    });
    expect(mocks.cliUpdate).toHaveBeenCalledWith("claude", "visible", native, tab);
    expect(latest.updating).toBe(true);
    await act(async () => latest.refresh());
    expect(mocks.cliVersionStatus).toHaveBeenCalledTimes(1);
    await act(async () => {
      pending.reject("CLI_INSTALL_CANCELLED");
      await expect(done).rejects.toBe("CLI_INSTALL_CANCELLED");
    });
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("claude", true);
    await act(async () => old.resolve(versionStatus("claude")));
    expect(latest.status).toBe(fresh);
    expect(latest.updating).toBe(false);
    expect(latest.error).toBe("CLI_INSTALL_CANCELLED");
  });

  it("does not treat an unverified legacy response as success", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("pi"));
    mocks.cliUpdate.mockResolvedValue({ ok: true, version: null });
    await render("pi");
    await act(async () => {
      await expect(latest.update("legacy", expected)).rejects.toThrow("CLI_VERIFY_FAILED");
    });
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("pi", true);
    expect(latest.error).toBe("CLI_VERIFY_FAILED");
  });
});
