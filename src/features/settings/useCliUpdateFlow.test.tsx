import { act, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  cliVersionStatus: vi.fn(),
  cliUpdatePlan: vi.fn(),
  cliUpdate: vi.fn(),
  listenCliUpdateProgress: vi.fn(),
}));
const terminalMocks = vi.hoisted(() => ({ launchCliInstallInTerminal: vi.fn() }));
vi.mock("@/lib/ipc", () => ({ ipc: mocks }));
vi.mock("@/lib/events", () => ({
  listenCliUpdateProgress: mocks.listenCliUpdateProgress,
}));
vi.mock("./cliInstallTerminal", () => ({
  launchCliInstallInTerminal: terminalMocks.launchCliInstallInTerminal,
}));
import type { CliUpdatePlan, CliVersionStatus, UpdateResult } from "@/lib/ipc";
import type { CliUpdateProgress } from "@/lib/events";
import type { EngineId } from "./providers";
import { useCliUpdateFlow, type CliUpdateFlow } from "./useCliUpdateFlow";

// React 18's act() requires this flag to be set by the test environment.
declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function versionStatus(engine: EngineId): CliVersionStatus {
  return {
    engine,
    installed: true,
    localVersion: "1.0.0",
    latestVersion: "1.1.0",
    updateAvailable: true,
    updateKind: "npm",
  };
}

function plan(engine: EngineId): CliUpdatePlan {
  return {
    engine,
    action: "update",
    kind: "npm",
    selectedPath: "/bin/" + engine,
    targetVersion: "1.1.0",
    willStopIdle: false,
    command: ["npm", "install", "-g", "pkg@latest"],
    manualCommand: "npm install -g pkg@latest",
    terminalCommand: null,
    canRun: true,
    blockers: [],
    platform: "macos",
  };
}

/** Renders the hook and captures its latest value. */
function Probe({ engine, capture }: { engine: EngineId; capture: (v: CliUpdateFlow) => void }) {
  const value = useCliUpdateFlow(engine);
  useEffect(() => {
    capture(value);
  });
  return null;
}

// The version store behind the flow is module-level session state keyed by
// engine: each test uses its own engine so it starts cold.
describe("useCliUpdateFlow", () => {
  let container: HTMLDivElement;
  let root: Root | null;
  let latest: CliUpdateFlow;
  const capture = (v: CliUpdateFlow) => {
    latest = v;
  };
  /** The progress listener registered while a run is active. */
  let progressListener: ((events: CliUpdateProgress[]) => void) | null;

  beforeEach(() => {
    terminalMocks.launchCliInstallInTerminal.mockReset();
    for (const mock of Object.values(mocks)) mock.mockReset();
    mocks.listenCliUpdateProgress.mockImplementation(
      (cb: (events: CliUpdateProgress[]) => void) => {
        progressListener = cb;
        return Promise.resolve(() => {});
      },
    );
    progressListener = null;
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
    mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine));
    const nextRoot = createRoot(container);
    root = nextRoot;
    await act(async () => {
      nextRoot.render(<Probe engine={engine} capture={capture} />);
    });
  }

  it("begin fetches the execution plan and waits for confirmation", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("kimi"));
    await render("kimi");
    expect(latest.state.status).toBe("idle");

    await act(async () => {
      await latest.begin();
    });
    expect(latest.state.status).toBe("ready");
    expect(latest.state.plan?.command).toEqual(["npm", "install", "-g", "pkg@latest"]);
    // No run yet: no runId, no listener, no invoke.
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    expect(mocks.listenCliUpdateProgress).not.toHaveBeenCalled();
  });

  it("confirm streams only the current run's lines, then finishes done", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("pi"));
    const run = Promise.withResolvers<UpdateResult>();
    mocks.cliUpdate.mockReturnValue(run.promise);
    await render("pi");
    await act(async () => {
      await latest.begin();
    });

    await act(async () => {
      void latest.confirm();
    });
    expect(latest.state.status).toBe("running");
    expect(mocks.cliUpdate).toHaveBeenCalledTimes(1);
    const runId = mocks.cliUpdate.mock.calls[0][1] as string;
    expect(progressListener).not.toBeNull();

    await act(async () => {
      progressListener?.([
        { runId: "someone-else", engine: "pi", phase: "stdout", line: "foreign", exitOk: null },
        { runId, engine: "pi", phase: "stdout", line: "downloading", exitOk: null },
        { runId, engine: "pi", phase: "stderr", line: "warn: deprecated", exitOk: null },
        { runId, engine: "pi", phase: "finished", line: null, exitOk: true },
      ]);
    });
    expect(latest.state.logs).toEqual([
      { stream: "stdout", text: "downloading" },
      { stream: "stderr", text: "warn: deprecated" },
    ]);
    // The finished event alone doesn't close the run — the invoke result does.
    expect(latest.state.status).toBe("running");

    await act(async () => {
      run.resolve({ ok: true, version: "1.1.0", executablePath: "/bin/cli" });
      await run.promise;
    });
    expect(latest.state.status).toBe("done");
    // Success re-probes the version through the shared store.
    expect(mocks.cliVersionStatus.mock.calls.length).toBeGreaterThan(1);
  });

  it("a failed run surfaces the error and offers retry", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("omp"));
    mocks.cliUpdate.mockRejectedValue(new Error("npm boom"));
    await render("omp");
    await act(async () => {
      await latest.begin();
    });

    await act(async () => {
      await latest.confirm();
    });
    expect(latest.state.status).toBe("error");
    expect(latest.state.error).toBe("npm boom");
    // Keep the failed preview visible until retry fetches a new plan.
    expect(latest.state.plan).not.toBeNull();
  });

  it("close is a no-op while a run is active", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("claude"));
    const run = Promise.withResolvers<UpdateResult>();
    mocks.cliUpdate.mockReturnValue(run.promise);
    await render("claude");
    await act(async () => {
      await latest.begin();
    });
    await act(async () => {
      void latest.confirm();
    });

    await act(async () => {
      latest.close();
    });
    expect(latest.state.status).toBe("running");

    await act(async () => {
      run.resolve({ ok: true, version: "1.1.0", executablePath: "/bin/cli" });
      await run.promise;
    });
    await act(async () => {
      latest.close();
    });
    expect(latest.state.status).toBe("idle");
  });

  const tab = { id: "tab-1", instanceId: "pty-1" };
  const verified: UpdateResult = { ok: true, version: "1.1.0", executablePath: "/bin/codex" };
  const native = {
    ...plan("codex"), kind: "native" as const,
    terminalCommand: "preview only", command: ["/bin/bash", "-c", "installer"],
  };

  it("binds the exact PTY to the confirmed plan and waits for backend verification", async () => {
    const run = Promise.withResolvers<UpdateResult>();
    mocks.cliUpdatePlan.mockResolvedValue(native);
    mocks.cliUpdate.mockReturnValue(run.promise);
    terminalMocks.launchCliInstallInTerminal.mockResolvedValue({ ok: true, tab, release: vi.fn() });
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => { void latest.confirm(); });
    expect(terminalMocks.launchCliInstallInTerminal).toHaveBeenCalledWith();
    expect(mocks.cliUpdate).toHaveBeenCalledWith("codex", expect.any(String), {
      kind: "native", action: "update", selectedPath: "/bin/codex", targetVersion: "1.1.0",
      willStopIdle: false, command: native.command,
    }, tab);
    expect(mocks.listenCliUpdateProgress).not.toHaveBeenCalled();
    expect(latest.state.status).toBe("terminal");
    await act(async () => run.resolve(verified));
    expect(latest.state.status).toBe("done");
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("codex", true);
  });

  it("dismissal never starts a second run or hides a failed attempt from the shared store", async () => {
    const run = Promise.withResolvers<UpdateResult>();
    mocks.cliUpdatePlan.mockResolvedValue(native);
    mocks.cliUpdate.mockReturnValue(run.promise);
    terminalMocks.launchCliInstallInTerminal.mockResolvedValue({ ok: true, tab, release: vi.fn() });
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => {
      void latest.confirm();
      void latest.confirm();
    });
    expect(terminalMocks.launchCliInstallInTerminal).toHaveBeenCalledTimes(1);
    expect(mocks.cliUpdate).toHaveBeenCalledTimes(1);
    await act(async () => latest.close());
    expect(latest.state.status).toBe("idle");
    await act(async () => run.reject("CLI_TERMINAL_EXITED"));
    expect(latest.state.status).toBe("idle");
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("codex", true);
  });

  it("releases an unbound PTY after a plan change and requires a new confirmation", async () => {
    const release = vi.fn();
    mocks.cliUpdatePlan.mockResolvedValue(native);
    mocks.cliUpdate.mockRejectedValue("CLI_PLAN_CHANGED");
    terminalMocks.launchCliInstallInTerminal.mockResolvedValue({ ok: true, tab, release });
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => latest.confirm());
    expect(release).toHaveBeenCalledOnce();
    expect(latest.state.error).toBe("CLI_PLAN_CHANGED");
    expect(latest.state.plan).toBeNull();
    expect(mocks.cliVersionStatus.mock.calls).toEqual([["codex"], ["codex", true]]);
    await act(async () => latest.confirm());
    expect(mocks.cliUpdate).toHaveBeenCalledOnce();
    await act(async () => latest.begin());
    expect(mocks.cliUpdatePlan).toHaveBeenCalledTimes(2);
    expect(latest.state.status).toBe("ready");
  });

  it.each(["claude", "codex"] as const)("cannot submit a manual-only %s installation", async (engine) => {
    mocks.cliUpdatePlan.mockResolvedValue({
      ...plan(engine), action: "install", kind: "manual", canRun: false, selectedPath: null,
      targetVersion: null, command: [], blockers: ["CLI_NATIVE_VERSION_UNAVAILABLE"],
      manualCommand: "official manual command",
    } satisfies CliUpdatePlan);
    await render(engine);
    await act(async () => latest.begin());
    expect(latest.state.plan?.manualCommand).toBe("official manual command");
    await act(async () => latest.confirm());
    expect(terminalMocks.launchCliInstallInTerminal).not.toHaveBeenCalled();
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
  });

  it.each(["CLI_INSTALL_FAILED", "CLI_VERIFY_FAILED", "CLI_VERSION_MISMATCH", "connection lost"])(
    "does not release a potentially used installer tab on %s", async (message) => {
      const release = vi.fn();
      mocks.cliUpdatePlan.mockResolvedValue(native);
      mocks.cliUpdate.mockRejectedValue(message);
      terminalMocks.launchCliInstallInTerminal.mockResolvedValue({ ok: true, tab, release });
      await render("codex");
      await act(async () => latest.begin());
      await act(async () => latest.confirm());
      expect(latest.state.error).toBe(message);
      expect(release).not.toHaveBeenCalled();
    },
  );

  it("rejects callbacks from the previous dialog even if the same plan object is returned", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("pi"));
    await render("pi");
    await act(async () => latest.begin());
    const previous = latest;
    await act(async () => latest.close());
    await act(async () => latest.begin());
    await act(async () => { await previous.confirm(); previous.close(); });
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    expect(latest.state.status).toBe("ready");
  });

  it("ignores stale callbacks when switching engines before a reservation resolves", async () => {
    const opening = Promise.withResolvers<{ ok: true; tab: typeof tab; release: () => void }>();
    const release = vi.fn();
    terminalMocks.launchCliInstallInTerminal.mockReturnValue(opening.promise);
    mocks.cliUpdatePlan.mockResolvedValueOnce(native).mockResolvedValue(plan("pi"));
    await render("codex");
    await act(async () => latest.begin());
    const previous = latest;
    await act(async () => { void previous.confirm(); });
    await act(async () => root!.render(<Probe engine="pi" capture={capture} />));
    await act(async () => latest.begin());
    await act(async () => { previous.close(); await previous.begin(); await previous.confirm(); });
    await act(async () => opening.resolve({ ok: true, tab, release }));
    expect(release).toHaveBeenCalledOnce();
    expect(mocks.cliUpdatePlan.mock.calls).toEqual([["codex"], ["pi"]]);
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    expect(latest.state.plan?.engine).toBe("pi");
    expect(latest.state.status).toBe("ready");
  });

  it("can confirm a reopened plan before a discarded reservation finishes", async () => {
    const opening = Promise.withResolvers<{ ok: true; tab: typeof tab; release: () => void }>();
    const releaseOld = vi.fn();
    const releaseNew = vi.fn();
    const replacement = { id: "tab-2", instanceId: "pty-2" };
    mocks.cliUpdatePlan.mockResolvedValue(native);
    mocks.cliUpdate.mockResolvedValue(verified);
    terminalMocks.launchCliInstallInTerminal.mockReturnValueOnce(opening.promise)
      .mockResolvedValueOnce({ ok: true, tab: replacement, release: releaseNew });
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => { void latest.confirm(); });
    await act(async () => latest.close());
    await act(async () => latest.begin());
    await act(async () => latest.confirm());
    await act(async () => opening.resolve({ ok: true, tab, release: releaseOld }));
    expect(releaseOld).toHaveBeenCalledOnce();
    expect(releaseNew).not.toHaveBeenCalled();
    expect(mocks.cliUpdate).toHaveBeenCalledExactlyOnceWith("codex", expect.any(String), expect.anything(), replacement);
    expect(latest.state.status).toBe("done");
  });

  it("closing before the PTY opens releases the reservation and never binds it", async () => {
    const opening = Promise.withResolvers<{ ok: true; tab: typeof tab; release: () => void }>();
    const release = vi.fn();
    mocks.cliUpdatePlan.mockResolvedValue(native);
    terminalMocks.launchCliInstallInTerminal.mockReturnValue(opening.promise);
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => { void latest.confirm(); });
    expect(latest.state.status).toBe("launching");
    await act(async () => latest.close());
    await act(async () => opening.resolve({ ok: true, tab, release }));
    expect(latest.state.status).toBe("idle");
    expect(release).toHaveBeenCalledOnce();
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
  });

  it("does not invalidate the reopened dialog on a late terminal failure", async () => {
    const opening = Promise.withResolvers<never>();
    mocks.cliUpdatePlan.mockResolvedValue(native);
    terminalMocks.launchCliInstallInTerminal.mockReturnValueOnce(opening.promise);
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => { void latest.confirm(); });
    await act(async () => latest.close());
    await act(async () => latest.begin());
    await act(async () => opening.reject(new Error("old terminal")));
    expect(latest.state.status).toBe("ready");
    expect(latest.state.error).toBeNull();
    expect(mocks.cliVersionStatus).toHaveBeenCalledOnce();
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
  });

  it("explains a missing workspace and refreshes without starting the installer", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(native);
    terminalMocks.launchCliInstallInTerminal.mockResolvedValue({ ok: false, reason: "no-workspace" });
    await render("codex");
    await act(async () => latest.begin());
    await act(async () => latest.confirm());
    expect(latest.state.status).toBe("error");
    expect(latest.state.notice).toBe("no-workspace");
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    expect(mocks.cliVersionStatus).toHaveBeenLastCalledWith("codex", true);
  });

  it("ignores late planning responses and refuses manual plans", async () => {
    const stale = Promise.withResolvers<CliUpdatePlan>();
    mocks.cliUpdatePlan.mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce({ ...plan("omp"), kind: "manual", canRun: false });
    await render("omp");
    await act(async () => { void latest.begin(); });
    await act(async () => latest.close());
    await act(async () => latest.begin());
    await act(async () => stale.resolve(plan("omp")));
    expect(latest.state.plan?.kind).toBe("manual");
    await act(async () => latest.confirm());
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    expect(terminalMocks.launchCliInstallInTerminal).not.toHaveBeenCalled();
  });

  it.each(["success", "failure"])("closing during planning discards a late %s", async (outcome) => {
    const pending = Promise.withResolvers<CliUpdatePlan>();
    mocks.cliUpdatePlan.mockReturnValue(pending.promise);
    await render("grok");
    await act(async () => { void latest.begin(); });
    act(() => latest.close());
    await act(async () => {
      if (outcome === "success") pending.resolve(plan("grok"));
      else pending.reject(new Error("stale"));
    });
    expect(latest.state.status).toBe("idle");
    expect(latest.state.plan).toBeNull();
  });

  it("launches one in-app run on double confirm and keeps at most 200 lines", async () => {
    mocks.cliUpdatePlan.mockResolvedValue(plan("dsh"));
    const run = Promise.withResolvers<UpdateResult>();
    mocks.cliUpdate.mockReturnValue(run.promise);
    await render("dsh");
    await act(async () => { await latest.begin(); });
    await act(async () => {
      void latest.confirm();
      void latest.confirm();
    });
    const runId = latest.state.runId!;
    const batch: CliUpdateProgress[] = Array.from({ length: 203 }, (_, index) => ({
      runId, engine: "dsh", phase: "stdout", line: String(index), exitOk: null,
    }));
    act(() => progressListener?.(batch));
    expect(latest.state.logs).toHaveLength(200);
    expect(latest.state.logs[0]?.text).toBe("3");
    await act(async () => { run.resolve(verified); });
    expect(mocks.cliUpdate).toHaveBeenCalledTimes(1);
    expect(latest.state.status).toBe("done");
  });

  it("cannot submit a stale plan while a new plan is loading", async () => {
    const pending = Promise.withResolvers<CliUpdatePlan>();
    mocks.cliUpdatePlan.mockResolvedValueOnce(plan("agy")).mockReturnValueOnce(pending.promise);
    await render("agy");
    await act(async () => { await latest.begin(); });
    const oldConfirm = latest.confirm;
    await act(async () => { void latest.begin(); });
    await act(async () => { await oldConfirm(); });
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
    await act(async () => { pending.resolve(plan("agy")); });
    expect(latest.state.status).toBe("ready");
  });
});
