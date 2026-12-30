import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { CliUpdatePlan } from "@/lib/ipc";
import { CliUpdateDialog } from "./CliUpdateDialog";
import type { EngineId } from "./providers";
import type { CliUpdateFlow, CliUpdateFlowState } from "./useCliUpdateFlow";

void i18n;
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const LINE = "installer --version 1.2.3";

const terminalPlan: CliUpdatePlan = {
  engine: "claude",
  action: "update",
  kind: "native",
  selectedPath: "/opt/bin/claude",
  targetVersion: "1.2.3",
  willStopIdle: false,
  command: [LINE],
  manualCommand: "curl -fsSL https://claude.ai/install.sh | bash",
  terminalCommand: LINE,
  canRun: true,
  blockers: [],
  platform: "macos",
};

let container: HTMLDivElement;
let root: Root | null;

function flow(state: Partial<CliUpdateFlowState>): CliUpdateFlow {
  return {
    state: {
      status: "ready",
      plan: terminalPlan,
      error: null,
      notice: null,
      runId: null,
      logs: [],
      ...state,
    },
    begin: vi.fn(),
    confirm: vi.fn(),
    close: vi.fn(),
  };
}

async function render(value: CliUpdateFlow) {
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <MemoryRouter>
        <CliUpdateDialog engine={(value.state.plan?.engine ?? "claude") as EngineId} flow={value} />
      </MemoryRouter>,
    ),
  );
}

const text = () => document.body.textContent ?? "";

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
});

afterEach(async () => {
  if (root) await act(async () => root!.unmount());
  root = null;
  container.remove();
});

describe("CliUpdateDialog terminal installs", () => {
  it("discloses the managed idle OpenCode stop before confirming the plan", async () => {
    const value = flow({
      plan: {
        ...terminalPlan, engine: "opencode", kind: "npm", willStopIdle: true,
        command: ["npm", "install", "-g", "opencode-ai"], terminalCommand: null,
        selectedPath: "/opt/local/bin/opencode", manualCommand: "",
      },
    });
    await render(value);
    const warning = document.querySelector('[role="alert"]')?.textContent;
    expect(warning).toContain("停止由它启动的空闲 OpenCode 服务");
    expect(text()).toContain("/opt/local/bin/opencode");
    expect(text()).toContain("目标版本 1.2.3");
    expect(value.confirm).not.toHaveBeenCalled();
    const confirm = [...document.querySelectorAll("button")].find((b) => b.textContent === "确认执行");
    await act(async () => confirm!.click());
    expect(value.confirm).toHaveBeenCalledOnce();
  });

  it("renders a manual plan without an execution button and without duplicate advice", async () => {
    const value = flow({
      plan: {
        ...terminalPlan, kind: "manual", canRun: false, command: [],
        blockers: ["CLI_MANUAL_UPDATE"], terminalCommand: null, manualCommand: "example upgrade",
      },
    });
    await render(value);
    expect(text().match(/使用原安装渠道手动更新/g)).toHaveLength(1);
    expect(text()).toContain("example upgrade");
    expect(text()).not.toContain("确认执行");
    expect(text()).not.toContain("CLI_MANUAL_UPDATE");
    expect(value.confirm).not.toHaveBeenCalled();
  });

  it("shows the shell-quoted npm invocation and explains OMP service turnover", async () => {
    const manualCommand = "& 'C:\\Node Tools\\npm.cmd' 'install' '-g' 'pkg@1.2.3'";
    await render(flow({ plan: {
      ...terminalPlan, engine: "omp", kind: "npm", command: ["C:\\Node Tools\\npm.cmd", "install", "-g", "pkg@1.2.3"],
      selectedPath: "C:\\Node Tools\\omp.cmd", manualCommand, terminalCommand: null,
    } }));
    expect(text()).toContain(i18n.t("settings.cliUpdateOmpService"));
    expect([...document.querySelectorAll("pre")].map((node) => node.textContent)).toEqual([
      "C:\\Node Tools\\omp.cmd", manualCommand,
    ]);
  });

  it("does not suggest reinstalling when only OpenCode retirement failed", async () => {
    await render(flow({ status: "error", error: "OPENCODE_RETIRE_FAILED" }));
    expect(text()).toContain(i18n.t("settings.cliUpdateErrors.OPENCODE_RETIRE_FAILED"));
    expect(text()).not.toContain(i18n.t("settings.cliUpdateRetry"));
  });

  it("offers manual installation guidance even without a command or blocker", async () => {
    await render(flow({
      plan: {
        ...terminalPlan, kind: "manual", action: "install", canRun: false,
        command: [], terminalCommand: null, manualCommand: "", selectedPath: null,
      },
    }));
    expect(text()).toContain("请按官方文档手动安装");
    expect(text()).not.toContain("确认执行");
  });

  it.each(["claude", "codex"])("keeps the official %s command selectable and explains why installation did not start", async (engine) => {
    const manualCommand = engine === "claude"
      ? terminalPlan.manualCommand
      : "curl -fsSL https://chatgpt.com/codex/install.sh | bash";
    const value = flow({ plan: {
      ...terminalPlan, engine, action: "install", kind: "manual", canRun: false,
      blockers: ["CLI_NATIVE_VERSION_UNAVAILABLE"], manualCommand, terminalCommand: null,
      targetVersion: null, command: [], selectedPath: null,
    } });
    await render(value);
    expect(document.querySelector('[role="alert"]')?.textContent).toContain("尚未开始安装");
    expect(text()).not.toContain("CLI_NATIVE_VERSION_UNAVAILABLE");
    const command = document.querySelector("pre");
    expect(command?.textContent).toBe(manualCommand);
    expect(command?.classList.contains("select-text")).toBe(true);
    expect(text()).not.toContain(i18n.t("settings.cliUpdateConfirm"));
    expect(text()).not.toContain(i18n.t("settings.cliUpdateRunInTerminal"));
    expect(value.confirm).not.toHaveBeenCalled();
  });

  it("keeps the primary and recovery failures in order, with diagnostics intact", async () => {
    await render(flow({ status: "error", error: "CLI_INSTALL_FAILED\nOPENCODE_RESTORE_FAILED\ndetail" }));
    expect(document.querySelector('[role="alert"]')?.textContent).toBe(
      "安装脚本执行失败，请查看终端输出。\n更新失败，且未能恢复 OpenCode 服务，请重新启动服务。\ndetail",
    );
    expect(text()).not.toContain(i18n.t("settings.cliUpdateSucceeded"));
  });

  it("gets a fresh plan on retry instead of running stale commands", async () => {
    const value = flow({ status: "error", error: "CLI_PLAN_CHANGED" });
    await render(value);
    expect(text()).toContain("安装路径或更新计划已变化，请重新确认。");
    const retry = [...document.querySelectorAll("button")].find((b) => b.textContent === "重试");
    await act(async () => retry!.click());
    expect(value.begin).toHaveBeenCalledOnce();
    expect(value.confirm).not.toHaveBeenCalled();
  });

  it("has all stable codes in each locale without relying on fallback", () => {
    for (const lang of ["zh", "en", "ko"]) {
      const translations = i18n.getResource(lang, "translation", "settings.cliUpdateErrors");
      expect(Object.keys(translations).sort()).toEqual(
        Object.keys(i18n.getResource("en", "translation", "settings.cliUpdateErrors")).sort(),
      );
      expect(i18n.getResource(lang, "translation", "settings.cliUpdateOmpService")).toBeTruthy();
      for (const code of [
        "OPENCODE_BUSY", "OPENCODE_UPDATING", "OPENCODE_STOP_FAILED", "OPENCODE_RESTORE_FAILED",
        "OPENCODE_RETIRE_FAILED", "CLI_INVALID_NPM_PREFIX",
        "OPENCODE_RESTART_REQUIRED", "CLI_PATH_CONFLICT", "CLI_NATIVE_VERSION_UNAVAILABLE",
        "CLI_MANUAL_UPDATE", "CLI_PLAN_CHANGED", "CLI_PATH_MISMATCH", "CLI_VERSION_MISMATCH",
        "CLI_VERIFY_FAILED", "CLI_INSTALL_FAILED", "CLI_INSTALL_CANCELLED", "CLI_TERMINAL_EXITED",
        "CLI_INSTALL_TIMEOUT", "TERMINAL_SPAWN_FAILED",
      ]) {
        expect(translations[code]).toBeTruthy();
        expect(translations[code]).not.toBe(code);
      }
    }
  });

  it.each(["CLI_INSTALL_TIMEOUT", "CLI_TERMINAL_EXITED", "CLI_INSTALL_CANCELLED", "CLI_VERIFY_FAILED"])(
    "shows the actual terminal outcome for %s", async (error) => {
      await render(flow({ status: "error", error }));
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t(`settings.cliUpdateErrors.${error}`));
      expect(text()).not.toContain(i18n.t("settings.cliUpdateInTerminal"));
    },
  );

  it("only displays success in the verified done state", async () => {
    await render(flow({ status: "done" }));
    expect(document.querySelector('[role="status"]')?.textContent).toBe(i18n.t("settings.cliUpdateSucceeded"));
    expect(text()).not.toContain(i18n.t("settings.cliUpdateInTerminal"));
  });

  it("previews the exact terminal line and confirms with Run in Terminal", async () => {
    await render(flow({}));
    expect(text()).toContain(i18n.t("settings.cliUpdateTerminalHint"));
    expect(text()).not.toContain(i18n.t("settings.cliUpdateStopIdle"));
    expect(text()).toContain(LINE);
    expect(text()).toContain(i18n.t("settings.cliUpdateRunInTerminal"));
  });

  it("once started, says so and offers the way to the terminal", async () => {
    await render(flow({ status: "terminal" }));
    expect(text()).toContain(i18n.t("settings.cliUpdateInTerminal"));
    expect(text()).toContain(i18n.t("settings.cliUpdateGoToTerminal"));
    expect(text()).not.toContain(i18n.t("settings.cliUpdateSucceeded"));
    // Output lives in the terminal tab: no in-app log box.
    expect(container.ownerDocument.querySelector("pre.max-h-56")).toBeNull();
    expect(text()).not.toContain(i18n.t("settings.cliUpdateWaitingOutput"));
  });

  it("renders the no-workspace notice from i18n", async () => {
    await render(flow({ status: "error", notice: "no-workspace" }));
    expect(text()).toContain(i18n.t("settings.cliUpdateNoWorkspace"));
  });
});
