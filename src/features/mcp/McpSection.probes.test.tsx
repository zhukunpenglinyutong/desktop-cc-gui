import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import type { McpConfigEntry, McpInventory } from "./types";
import {
  api, buttonExact, claudeProject, claudeUser, connectedProbe, engine, payload, renderSection, resetSection,
} from "./mcp-section-fixtures";
import { useChatStore } from "@/features/chat/store";

describe("McpSection", () => {
  it("checks on open, reuses fresh results, and re-checks only on demand", async () => {
    api.probe.mockImplementation(async (entry: McpConfigEntry) => {
      if (entry.name === "alpha") return connectedProbe(["a", "b"]);
      return {
        status: "needs_auth",
        message: "服务要求认证（HTTP 401）",
        tools: [],
        toolCount: 0,
        serverName: null,
        protocolVersion: null,
        elapsedMs: 5,
      };
    });
    await renderSection();
    // 打开即检测：只跑当前引擎里启用且可检测的条目（fixture 里 beta 已停用）。
    await vi.waitFor(() => {
      expect(document.body.textContent).toContain("已连接 · 2 个工具");
    });
    expect(api.probe.mock.calls.map((call) => call[0].name)).toEqual(["alpha"]);

    // 再挂载一次（≈ 快速再次打开）：新鲜结果直接复用，不再启动服务。
    resetSection();
    api.probe.mockClear();
    await renderSection();
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.probe).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("已连接 · 2 个工具");

    // 手动「检测全部」是强制重跑（同样只针对启用中的条目）。
    await act(async () => {
      buttonExact("检测全部").click();
    });
    await vi.waitFor(() => {
      expect(api.probe).toHaveBeenCalledTimes(1);
      expect(api.probe.mock.calls[0][0].name).toBe("alpha");
    });
  });

  it("never auto-probes an on-demand entry: probing would start the server it defers", async () => {
    const gamma: McpConfigEntry = { ...claudeUser(), id: "claude_user:gamma", name: "gamma" };
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [{ ...claudeUser(), launchMode: "onDemand" }, gamma],
              errors: [],
            },
          }),
        ],
      }),
    );
    await renderSection();
    // gamma (eager) is probed; once that lands the auto-probe pass is over.
    await vi.waitFor(() => {
      expect(api.probe).toHaveBeenCalled();
    });
    expect(api.probe.mock.calls.map((call) => call[0].name)).toEqual(["gamma"]);
    // The on-demand row says so instead of looking idle.
    const alphaRow = [...document.querySelectorAll("li")].find((li) =>
      li.textContent?.includes("alpha"),
    );
    const launch = alphaRow?.querySelector('button[aria-label="alpha 按需启动"]');
    expect(launch?.getAttribute("aria-pressed")).toBe("true");
    expect(launch?.textContent).toBe("");
  });

  it("switches launch mode from the row icon, and a blocked entry explains instead of writing", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [
                claudeUser(),
                { ...claudeProject(), enabled: true, launchModeUnsupported: "transport" },
              ],
              errors: [],
            },
          }),
        ],
      }),
    );
    await renderSection();
    const alphaLaunch = document.querySelector<HTMLButtonElement>(
      'button[aria-label="alpha 按需启动"]',
    );
    expect(alphaLaunch?.getAttribute("aria-pressed")).toBe("false");
    await act(async () => {
      alphaLaunch?.click();
    });
    expect(api.setLaunchMode).toHaveBeenCalledWith(
      expect.objectContaining({ id: "claude_user:alpha" }),
      "onDemand",
      null,
    );

    api.setLaunchMode.mockClear();
    const betaLaunch = document.querySelector<HTMLButtonElement>(
      'button[aria-label="beta 按需启动"]',
    );
    // Still hoverable/focusable so the reason tooltip shows; the click is inert.
    expect(betaLaunch?.getAttribute("aria-disabled")).toBe("true");
    expect(betaLaunch?.hasAttribute("disabled")).toBe(false);
    expect(
      betaLaunch?.getAttribute("title") || betaLaunch?.getAttribute("aria-description"),
    ).toContain("只有 stdio 服务能按需启动");
    await act(async () => {
      betaLaunch?.click();
    });
    expect(api.setLaunchMode).not.toHaveBeenCalled();
  });

  it("shows the declared tool count even when the name list is truncated", async () => {
    // 详情列表封顶 40 个名字，但数量必须是服务声明的实际总数。
    const names = Array.from({ length: 40 }, (_, index) => `tool-${index}`);
    api.probe.mockResolvedValue(connectedProbe(names, 139));
    await renderSection();
    await vi.waitFor(() => {
      expect(document.body.textContent).toContain("已连接 · 139 个工具");
    });
  });

  it("skips disabled entries and shows the needs-sign-in state", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [
                { ...claudeUser(), id: "claude_user:beta", name: "beta", enabled: true },
                { ...claudeUser(), enabled: false },
              ],
              errors: [],
            },
          }),
          payload().engines[1],
        ],
      }),
    );
    api.probe.mockImplementation(async (entry: McpConfigEntry) =>
      entry.name === "beta"
        ? {
            status: "needs_auth" as const,
            message: "服务要求认证（HTTP 401）",
            tools: [],
            toolCount: 0,
            serverName: null,
            protocolVersion: null,
            elapsedMs: 5,
          }
        : connectedProbe(),
    );
    await renderSection();
    await vi.waitFor(() => {
      expect(document.body.textContent).toContain("需要登录");
    });
    // 停用的 alpha 不启动，只检测启用的 beta。
    expect(api.probe.mock.calls.map((call) => call[0].name)).toEqual(["beta"]);
  });

  it("never auto-probes a server whose config came with the workspace", async () => {
    api.inventory.mockResolvedValue(
      payload({
        engines: [
          engine("claude", {
            config: {
              entries: [{ ...claudeProject(), enabled: true }, claudeUser()],
              errors: [],
            },
          }),
          payload().engines[1],
        ],
      }),
    );
    api.probe.mockResolvedValue(connectedProbe());
    await renderSection();
    await vi.waitFor(() => {
      expect(api.probe).toHaveBeenCalled();
    });
    // Opening the page runs only the user's own server; the repo's `.mcp.json`
    // entry waits for an explicit, confirmed check.
    expect(api.probe.mock.calls.map((call) => call[0].name)).toEqual(["alpha"]);
  });

  it("surfaces a probe transport failure next to the row", async () => {
    api.probe.mockResolvedValue({
      status: "failed",
      message: "启动失败：No such file or directory",
      tools: [],
      toolCount: 0,
      serverName: null,
      protocolVersion: null,
      elapsedMs: 3,
    });
    await renderSection();
    const alphaRow = [...document.querySelectorAll("li")].find((row) =>
      row.textContent?.includes("alpha"),
    );
    await vi.waitFor(() => {
      expect(alphaRow?.textContent).toContain("连接失败");
    });
    // 失败原因在 title 上，不把错误正文塞满行内。
    expect(
      alphaRow?.querySelector('[title*="启动失败"]'),
    ).toBeTruthy();
  });

  it("does not expose the old workspace's toggles while the next inventory loads", async () => {
    await renderSection();
    expect(document.querySelector('[aria-label="启用 beta"]')).not.toBeNull();
    let release!: (result: McpInventory) => void;
    api.inventory.mockReturnValueOnce(new Promise<McpInventory>((resolve) => { release = resolve; }));
    await act(async () => {
      useChatStore.setState({ active: { workspacePath: "/ws-b" } as never });
    });
    expect(document.querySelector('[aria-label="启用 beta"]')).toBeNull();
    expect(api.setEnabled).not.toHaveBeenCalled();
    await act(async () => release(payload()));
    expect(document.querySelector('[aria-label="启用 beta"]')).not.toBeNull();
  });

  it("workspace switches cannot be overwritten by a late response", async () => {
    let releaseA: (value: McpInventory) => void = () => undefined;
    api.inventory.mockImplementationOnce(
      () =>
        new Promise<McpInventory>((resolve) => {
          releaseA = resolve;
        }),
    );
    const workspace = (path: string) =>
      ({
        engine: "claude",
        sessionId: null,
        workspacePath: path,
      }) as never;
    useChatStore.setState({ active: workspace("/ws-a") });
    await renderSection();

    api.inventory.mockResolvedValue(
      payload({
        engines: [
          {
            ...payload().engines[0],
            config: {
              entries: [{ ...claudeUser(), name: "from-b" }],
              errors: [],
            },
          },
          payload().engines[1],
        ],
      }),
    );
    await act(async () => {
      useChatStore.setState({ active: workspace("/ws-b") });
    });
    expect(document.body.textContent).toContain("from-b");

    // The late /ws-a response must not replace the newer /ws-b state.
    await act(async () => {
      releaseA(
        payload({
          engines: [
            {
              ...payload().engines[0],
              config: {
                entries: [{ ...claudeUser(), name: "from-a" }],
                errors: [],
              },
            },
            payload().engines[1],
          ],
        }),
      );
    });
    expect(document.body.textContent).toContain("from-b");
    expect(document.body.textContent).not.toContain("from-a");
  });
});
