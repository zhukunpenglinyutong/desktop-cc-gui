import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  cliVersionStatus: vi.fn(),
  cliUpdatePlan: vi.fn(),
  cliUpdate: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc: mocks }));

import "@/lib/i18n";
import type { CliUpdatePlan, CliVersionStatus } from "@/lib/ipc";
import { CliHeaderActions } from "./CliHeaderActions";
import type { EngineId } from "./providers";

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

// The version store is module-level session state keyed by engine: each
// test uses its own engine so it starts cold without resetting the module.
describe("CliHeaderActions", () => {
  let container: HTMLDivElement;
  let root: Root | null;

  beforeEach(() => {
    mocks.cliVersionStatus.mockReset();
    mocks.cliUpdatePlan.mockReset();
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
      nextRoot.render(<CliHeaderActions engine={engine} />);
    });
  }

  it.each([
    ["claude", "1.2.3 (Claude Code)", "v1.2.3 (Claude Code)", "native"],
    ["codex", "codex-cli 1.2.3", "codex-cli 1.2.3", "native"],
    ["opencode", "1.2.3", "v1.2.3", "npm"],
    ["pi", "v1.2.3", "v1.2.3", "npm"],
    ["omp", "omp 1.2.3", "omp 1.2.3", "npm"],
    ["kimi", "Kimi Code CLI 1.2.3", "Kimi Code CLI 1.2.3", "npm"],
    ["minimax", "mcode 1.2.3", "mcode 1.2.3", null],
    ["qoder", "qodercli 1.2.3", "qodercli 1.2.3", null],
    ["qoder-cn", "qoderclicn 1.2.3", "qoderclicn 1.2.3", null],
    ["grok", "grok 1.2.3", "grok 1.2.3", null],
    ["codebuddy", "CodeBuddy Code v1.2.3", "CodeBuddy Code v1.2.3", null],
    ["dsh", "dsh version 1.2.3", "dsh version 1.2.3", "npm"],
    ["agy", "agy 1.2.3", "agy 1.2.3", null],
  ] as const)("shows the %s banner once and exposes only its supported action", async (engine, localVersion, label, updateKind) => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine, {
      localVersion, updateKind, updateAvailable: !!updateKind, latestVersion: updateKind ? "2.0.0" : null,
    }));
    await render(engine);
    expect(container.textContent).toBe(label + (updateKind ? "更新至 2.0.0" : ""));
    expect(container.querySelectorAll("button")).toHaveLength(updateKind ? 3 : 2);
    expect(mocks.cliUpdatePlan).not.toHaveBeenCalled();
  });

  it("update available: version and CTA ride in one segmented pill", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("claude"));
    await render("claude");
    const text = container.textContent ?? "";
    expect(text).toContain("v2.1.228 (Claude Code)");
    expect(text).toContain("更新至 2.1.267");
    // The old "→ version" warning badge is gone — the CTA carries the target.
    expect(text).not.toContain("→ 2.1.267");
    expect(container.querySelector('[aria-label="已是最新"]')).toBeNull();
    // Docs and refresh are icon-only ghost buttons, no visible labels.
    expect(container.querySelector('[aria-label="官方文档"]')).not.toBeNull();
    expect(text).not.toContain("官方文档");
    // Version status and the update CTA are segments of a single pill.
    const cta = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("更新至"),
    );
    expect(cta?.parentElement?.textContent).toContain("v2.1.228 (Claude Code)");
  });

  it("up to date: the check rides inside the pill's status segment, no CTA segment", async () => {
    mocks.cliVersionStatus.mockResolvedValue(
      versionStatus("codex", { updateAvailable: false }),
    );
    await render("codex");
    const text = container.textContent ?? "";
    expect(text).toContain("v2.1.228 (Claude Code)");
    expect(text).not.toContain("已是最新");
    expect(container.querySelector('[aria-label="已是最新"]')).not.toBeNull();
    expect(text).not.toContain("更新至");
  });

  it.each([
    ["notFound", "未检测到", true],
    ["launchFailed", "启动失败", false],
    ["versionFailed", "检查失败", false],
  ] as const)("Codex %s offers installation only when missing", async (probeError, label, install) => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("codex", {
      installed: false, localVersion: null, probeError, updateAvailable: false,
    }));
    await render("codex");
    expect(container.textContent).toContain(label);
    expect([...container.querySelectorAll("button")].some(b => b.textContent === "安装")).toBe(install);
  });

  it("not installed: badge plus install CTA", async () => {
    mocks.cliVersionStatus.mockResolvedValue(
      versionStatus("pi", {
        installed: false,
        localVersion: null,
        latestVersion: null,
        updateAvailable: false,
      }),
    );
    await render("pi");
    const text = container.textContent ?? "";
    expect(text).toContain("未安装");
    expect(text).toContain("安装");
  });

  it("refresh button spins while a probe is in flight", async () => {
    let resolveProbe: (s: CliVersionStatus) => void = () => {};
    mocks.cliVersionStatus.mockImplementation(
      () => new Promise<CliVersionStatus>((resolve) => { resolveProbe = resolve; }),
    );
    await render("omp");
    const refreshBtn = container.querySelector<HTMLButtonElement>(
      '[aria-label="刷新版本信息"]',
    );
    expect(refreshBtn).not.toBeNull();
    expect(refreshBtn!.disabled).toBe(true);
    // Same spin feedback as the 变更 panel's refresh while the probe runs.
    expect(refreshBtn!.querySelector(".animate-refresh-spin")).not.toBeNull();
    await act(async () => {
      resolveProbe(versionStatus("omp"));
    });
  });

  it("offers a manual OMP update even when automatic updates are unavailable", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("omp", {
      updateKind: "manual", updateAvailable: false, latestVersion: null,
    }));
    mocks.cliUpdatePlan.mockResolvedValue({
      engine: "omp", kind: "manual", action: "update", canRun: false,
      command: [], blockers: ["CLI_MANUAL_UPDATE"], platform: "windows",
      selectedPath: "C:\\Tools\\omp.exe", targetVersion: null, willStopIdle: false,
      manualCommand: "", terminalCommand: null,
    });
    await render("omp");
    const manual = [...container.querySelectorAll("button")].find((b) => b.textContent === "手动更新");
    expect(manual).toBeDefined();
    await act(async () => manual!.click());
    expect(mocks.cliUpdatePlan).toHaveBeenCalledWith("omp");
    expect(document.body.textContent).toContain("当前程序不支持原地更新，请使用原安装渠道手动更新。");
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
  });

  it("keeps guidance reachable with an available update and no automatic channel", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("pi", { updateKind: null }));
    await render("pi");
    expect(container.textContent).toContain("手动更新");
  });

  it.each([
    ["claude", "manual"], ["codex", "manual"], ["claude", "native"], ["codex", "native"],
  ] as const)("opens manual instructions for missing %s without a target (%s)", async (engine, updateKind) => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine, {
      installed: false, probeError: "notFound", localVersion: null, latestVersion: null,
      updateAvailable: false, updateKind,
    }));
    const manualCommand = engine === "claude"
      ? "curl -fsSL https://claude.ai/install.sh | bash"
      : "curl -fsSL https://chatgpt.com/codex/install.sh | bash";
    mocks.cliUpdatePlan.mockResolvedValue({
      engine, kind: "manual", action: "install", canRun: false, selectedPath: null, targetVersion: null,
      command: [], manualCommand, terminalCommand: null, willStopIdle: false,
      blockers: ["CLI_NATIVE_VERSION_UNAVAILABLE"], platform: "macos",
    } satisfies CliUpdatePlan);
    await render(engine);
    const button = [...container.querySelectorAll("button")].find((b) => b.textContent === "手动安装");
    expect(button).toBeDefined();
    await act(async () => button!.click());
    expect(mocks.cliUpdatePlan).toHaveBeenCalledExactlyOnceWith(engine);
    expect(document.querySelector('[role="alert"]')?.textContent).toContain("尚未开始安装");
    expect(document.querySelector("pre")?.textContent).toBe(manualCommand);
    expect(document.body.textContent).not.toContain("确认执行");
    expect(document.body.textContent).not.toContain("在终端中运行");
    expect(mocks.cliUpdate).not.toHaveBeenCalled();
  });

  it("never offers a lifecycle action for desktop-bundled Codex", async () => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus("codex", { bundled: true, updateKind: null }));
    await render("codex");
    expect(container.querySelectorAll("button")).toHaveLength(2);
  });

  it.each(["claude", "codex"] as const)("keeps manual guidance reachable for installed %s without native metadata", async (engine) => {
    mocks.cliVersionStatus.mockResolvedValue(versionStatus(engine, {
      updateKind: "native", latestVersion: null, updateAvailable: false,
    }));
    await render(engine);
    expect(container.textContent).toContain("手动更新");
    expect(container.querySelector('[aria-label="已是最新"]')).toBeNull();
  });

  it("surfaces a localized failure outside the closed dialog", async () => {
    mocks.cliVersionStatus.mockRejectedValue(new Error("OPENCODE_UPDATING"));
    await render("opencode");
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("OpenCode 正在更新，请稍后重试。");
  });
});
