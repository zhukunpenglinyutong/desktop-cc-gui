import { act } from "react";
import { describe, expect, it } from "vitest";
import type { McpConfigEntry } from "./types";
import {
  api, buttonExact, claudeProject, claudeUser, engine, engineTab, payload, renderSection,
} from "./mcp-section-fixtures";
import i18n from "@/lib/i18n";
import { engineLabel } from "./labels";

describe("McpSection", () => {
  it("offers configuration management only for sources and entries with permissions", async () => {
    const codexProject: McpConfigEntry = {
      ...claudeProject(), id: "codex_project:project", name: "project", engine: "codex", source: "codex_project",
    };
    const codexUser: McpConfigEntry = {
      ...codexProject,
      id: "codex_user:user",
      name: "user",
      source: "codex_user",
      scope: "user",
      workspaceFile: false,
      updatable: true,
      deletable: true,
    };
    api.inventory.mockResolvedValue(payload({ engines: [
      engine("claude", {
        sources: [{ source: "claude_user", path: "claude.json", exists: true }],
        config: { entries: [claudeProject()], errors: [] },
      }),
      engine("codex", {
        sources: [
          { source: "codex_user", path: "config.toml", exists: true, creatable: true,
            crudForm: { transports: ["stdio", "http"], enabledOnCreate: true, workingDirectory: true } },
          { source: "codex_project", path: ".codex/config.toml", exists: true, creatable: false, crudReasonCode: "unsafe_workspace_file" },
        ],
        config: { entries: [codexUser, codexProject], errors: [] },
      }),
    ] }));
    await renderSection();
    expect(document.body.textContent).not.toContain("新增服务");
    expect(document.querySelector('[aria-label="编辑 beta"]')).toBeNull();
    await act(async () => engineTab("Codex").click());
    expect(buttonExact("新增服务")).toBeTruthy();
    expect(document.querySelector('li > button[aria-label="编辑 user"]')).not.toBeNull();
    expect(document.querySelector('li > button[aria-label="删除 user"]')).not.toBeNull();
    expect(document.querySelector('[aria-label="编辑 project"]')).toBeNull();
    expect(document.querySelector('[aria-label="删除 project"]')).toBeNull();
    expect(document.body.textContent).toContain("不能通过项目配置的链接或工作区外的路径修改服务。");
  });

  it.each([
    ["codex", "codex_user", "codex_project", ".codex/config.toml"],
    ["omp", "omp_user", "omp_project", ".omp/mcp.json"],
  ] as const)("offers management for both %s scopes when the backend allows it", async (id, userSource, projectSource, projectPath) => {
    const userPath = `/home/u/${projectPath}`;
    const project: McpConfigEntry = {
      ...claudeProject(), id: `${projectSource}:project`, engine: id, name: "project", source: projectSource,
      path: projectPath, updatable: true, deletable: true,
    };
    const user: McpConfigEntry = {
      ...project, id: `${userSource}:user`, name: "user", source: userSource, scope: "user",
      workspaceFile: false, path: userPath,
    };
    api.inventory.mockResolvedValue(payload({ engines: [engine(id, {
      sources: [user, project].map(({ source, path }) => ({
        source, path, exists: true, creatable: true,
        crudForm: { transports: ["stdio", "http"], enabledOnCreate: true, workingDirectory: true },
      })),
      config: { entries: [user, project], errors: [] },
    })] }));
    await renderSection();
    await act(async () => {
      for (const type of ["pointerdown", "mousedown", "mouseup", "click"]) {
        buttonExact("新增服务到…").dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }));
      }
    });
    const menu = document.querySelector('[role="dialog"][aria-label="新增服务"]');
    const items = [...(menu?.querySelectorAll("button") ?? [])];
    expect(items.map((item) => item.textContent?.trim())).toEqual(
      [userSource, projectSource].map((source) => i18n.t(`mcp.source.${source}`)),
    );
    await act(async () => items[1].click());
    expect(document.body.textContent).toContain("新增 MCP 服务");
    expect(document.body.textContent).toContain(projectPath);
    expect(document.querySelector('[role="dialog"][aria-label="新增服务"]')).toBeNull();
    for (const name of ["user", "project"]) {
      expect(document.querySelector(`[aria-label="编辑 ${name}"]`)).not.toBeNull();
      expect(document.querySelector(`[aria-label="删除 ${name}"]`)).not.toBeNull();
    }
    expect(document.body.textContent).not.toContain("暂不支持新增、编辑或删除");
    if (id === "codex") expect(document.body.textContent).toContain("仅在受信任的工作区生效");
  });

  it("shows an unadapted source without managing or automatically checking its services", async () => {
    const kimi: McpConfigEntry = {
      ...claudeProject(),
      id: "kimi_user:example",
      engine: "kimi",
      name: "example",
      source: "kimi_user",
      scope: "user",
      workspaceFile: false,
      path: "/home/u/.kimi-code/mcp.json",
      enabled: true,
      writable: false,
      readonlyReasonCode: "unverified_write",
    };
    api.inventory.mockResolvedValue(payload({ engines: [
      engine("kimi", {
        sources: [
          { source: "kimi_user", path: kimi.path, exists: true, creatable: false, crudReasonCode: "unverified" },
        ],
        config: { entries: [kimi], errors: [] },
      }),
    ] }));
    await renderSection();
    expect(document.body.textContent).toContain("当前版本未适配此来源的 MCP 配置管理，可查看现有配置。");
    expect(document.body.textContent).toContain(kimi.name);
    expect(document.body.textContent).not.toContain("新增服务");
    expect(document.querySelector('[aria-label="编辑 example"], [aria-label="删除 example"]')).toBeNull();
    expect(api.probe).not.toHaveBeenCalled();
    await act(async () => buttonExact("检测全部").click());
    expect(api.probe).toHaveBeenCalledWith(kimi, null);
  });

  it("keeps config and runtime separate; a read-only entry keeps an inert switch with its reason", async () => {
    await renderSection();
    expect(document.body.textContent).toContain("alpha");
    expect(document.body.textContent).toContain("beta");
    // Runtime section explains why it is empty instead of claiming no servers.
    expect(document.body.textContent).toContain("运行时清单");
    expect(document.body.textContent).toContain("没有运行中的会话，无法观测运行时状态");
    // Read-only entry: the switch stays and shows the real state, but it is
    // inert and carries the reason — no lock icon in its place.
    const alphaRow = [...document.querySelectorAll("li")].find((row) =>
      row.textContent?.includes("alpha"),
    );
    const toggle = alphaRow?.querySelector<HTMLButtonElement>('button[aria-label="启用 alpha"]');
    expect(toggle?.getAttribute("aria-pressed")).toBe("true");
    expect(toggle?.getAttribute("aria-disabled")).toBe("true");
    expect(toggle?.getAttribute("title")).toContain("只读展示");
    expect(alphaRow?.querySelector("svg.lucide-lock")).toBeNull();
    await act(async () => {
      toggle?.click();
    });
    expect(api.setEnabled).not.toHaveBeenCalled();
  });

  it("keeps the enable switch in the detail dialog for a read-only entry, disabled", async () => {
    await renderSection();
    await act(async () => {
      document.querySelector<HTMLButtonElement>('button[aria-label="查看 alpha 详情"]')?.click();
    });
    const dialogSwitch = document.querySelector<HTMLInputElement>(
      '[role="dialog"] input[aria-label="启用 alpha"]',
    );
    expect(dialogSwitch?.checked).toBe(true);
    expect(dialogSwitch?.disabled).toBe(true);
  });

  it("tells why a Claude entry's switch is inert when no workspace is open", async () => {
    // Claude 的启停按工作区记录：没有工作区时后端只给原因码、不给字面文案。
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [
                { ...claudeUser(), readonlyReason: null, readonlyReasonCode: "needs_workspace" },
              ],
              errors: [],
            },
          }),
        ],
      }),
    );
    await renderSection();
    const toggle = document.querySelector<HTMLButtonElement>('button[aria-label="启用 alpha"]');
    expect(toggle?.getAttribute("aria-disabled")).toBe("true");
    // A bare "只读" leaves the user guessing why the switch does nothing.
    expect(toggle?.getAttribute("title")).not.toBe("只读");
    expect(toggle?.getAttribute("title")).toContain("工作区");
  });

  it("switches engines and shows the not-installed notice for Codex", async () => {
    await renderSection();
    await act(async () => {
      engineTab("Codex CLI").click();
    });
    expect(document.body.textContent).toContain("gamma");
    expect(document.body.textContent).not.toContain("alpha");
    expect(document.body.textContent).toContain("该 CLI 未安装");
    expect(document.body.textContent).toContain("当前引擎不支持运行时查询");
  });

  it("toggles a writable entry without opening its detail dialog", async () => {
    await renderSection();
    const betaRow = [...document.querySelectorAll("li")].find((row) =>
      row.textContent?.includes("beta"),
    );
    const toggle = betaRow?.querySelector<HTMLButtonElement>('button[aria-label="启用 beta"]');
    // Icon-only: the state lives in aria-pressed, not in visible text.
    expect(toggle?.getAttribute("aria-pressed")).toBe("false");
    expect(toggle?.textContent).toBe("");
    await act(async () => {
      toggle?.click();
    });
    expect(api.setEnabled).toHaveBeenCalledWith(
      expect.objectContaining({ id: "claude_project:beta" }),
      true,
      null,
    );
    expect(api.inventory).toHaveBeenCalledTimes(2);
    // The row click opens details; the switch must not.
    expect(document.querySelector('[aria-label="查看 beta 详情"]')).toBeTruthy();
    expect(
      [...document.querySelectorAll("h3")].some((heading) =>
        heading.textContent?.includes("beta 详情"),
      ),
    ).toBe(false);
  });

  it("distinguishes a source parse error from an empty config list", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [],
              errors: [
                {
                  source: "claude_project",
                  path: "/ws/.mcp.json",
                  message: "/ws/.mcp.json: invalid JSON: boom",
                },
              ],
            },
          }),
          payload().engines[1],
        ],
      }),
    );
    await renderSection();
    expect(document.body.textContent).toContain("invalid JSON");
    expect(document.body.textContent).toContain("/ws/.mcp.json");
    expect(document.body.textContent).toContain("当前引擎没有可展示的 MCP 配置");
  });

  it("renders a tab per engine, including ones without MCP", async () => {
    await renderSection();
    for (const label of ["Claude Code", "Codex CLI", "Kimi CLI", "PI CLI"]) {
      expect(engineTab(label)).toBeTruthy();
    }
    await act(async () => {
      engineTab("PI CLI").click();
    });
    expect(document.body.textContent).toContain("PI CLI 未内置 MCP");
    // No config inventory is faked for an engine that has no MCP at all.
    expect(document.body.textContent).not.toContain("配置清单");
  });

  it("covers every engine the backend drives (mirrors config::ENGINES)", async () => {
    const all = [
      "claude",
      "kimi",
      "grok",
      "codex",
      "pi",
      "omp",
      "dsh",
      "agy",
      "opencode",
      "qoder",
      "qoder-cn",
    ] as const;
    api.inventory.mockResolvedValue(payload({
      engines: all.map((id) => engine(id, { support: id === "pi" ? "none" : "native" })),
    }));
    await renderSection();
    const labels = all.map((id) => engineLabel(id));
    // 每个引擎都有页签与品牌名（后端 ENGINES → CLI_DISPLAY_NAMES 无缺口）。
    expect(labels).toHaveLength(11);
    expect(new Set(labels).size).toBe(11);
    for (const label of labels) {
      expect(engineTab(label)).toBeTruthy();
    }
  });

  it("lists the source files it reads when an engine has no entries yet", async () => {
    await renderSection();
    await act(async () => {
      engineTab("Kimi CLI").click();
    });
    expect(document.body.textContent).toContain("本页读取这些文件");
    expect(document.body.textContent).toContain("/home/u/.kimi-code/mcp.json");
    expect(document.body.textContent).toContain("/ws/.kimi-code/mcp.json");
    expect(document.body.textContent).toContain("（尚未创建）");
  });

  it("localizes the read-only reason code and deep links the engine tab", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          payload().engines[0],
          engine("kimi", {
            config: {
              entries: [
                {
                  ...claudeProject(),
                  id: "kimi_user:alpha",
                  engine: "kimi",
                  source: "kimi_user",
                  path: "/home/u/.kimi-code/mcp.json",
                  writable: false,
                  readonlyReason: null,
                  readonlyReasonCode: "unverified_write",
                },
              ],
              errors: [],
            },
          }),
        ],
      }),
    );
    window.location.hash = "#/settings?page=mcp&engine=kimi";
    await renderSection();
    // The deep link selected Kimi without a click.
    expect(engineTab("Kimi CLI").getAttribute("aria-pressed")).toBe("true");
    // The switch's title carries the localized reason, not the raw code.
    expect(document.body.textContent).not.toContain("unverified_write");
    const toggle = document.querySelector<HTMLElement>('[title*="还未在本机真实 CLI 上验证"]');
    expect(toggle?.tagName).toBe("BUTTON");
    expect(toggle?.getAttribute("aria-disabled")).toBe("true");
  });

  it("searches runtime entries too, with a distinct no-match message", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          {
            ...payload().engines[0],
            runtime: {
              status: "ready",
              reason: null,
              workspace: "/ws",
              sessionId: "s-1",
              collectedAt: Date.now(),
              entries: [
                {
                  name: "alpha-tools",
                  status: "connected",
                  builtin: false,
                  toolNames: ["search", "fetch"],
                  resourcesCount: 0,
                  templatesCount: 0,
                },
                {
                  name: "beta-tools",
                  status: "failed",
                  builtin: false,
                  toolNames: [],
                  resourcesCount: 0,
                  templatesCount: 0,
                },
              ],
            },
          },
          payload().engines[1],
        ],
      }),
    );
    await renderSection();
    expect(document.body.textContent).toContain("alpha-tools");
    expect(document.body.textContent).toContain("beta-tools");

    await act(async () => {
      const input = document.querySelector<HTMLInputElement>('input[placeholder]');
      if (!input) throw new Error("search input missing");
      const setter = Object.getOwnPropertyDescriptor(
        window.HTMLInputElement.prototype,
        "value",
      )?.set;
      setter?.call(input, "alpha");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(document.body.textContent).toContain("alpha-tools");
    expect(document.body.textContent).not.toContain("beta-tools");

    await act(async () => {
      const input = document.querySelector<HTMLInputElement>('input[placeholder]');
      const setter = Object.getOwnPropertyDescriptor(
        window.HTMLInputElement.prototype,
        "value",
      )?.set;
      setter?.call(input, "ghost");
      input?.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(document.body.textContent).toContain("没有匹配的服务");
  });

  it("filters to runtime only and hides the config section", async () => {
    await renderSection();
    await act(async () => {
      buttonExact("运行时").click();
    });
    expect(document.body.textContent).not.toContain("alpha");
    expect(document.body.textContent).toContain("运行时清单");
  });
});
