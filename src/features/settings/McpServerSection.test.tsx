import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mcpServerStatus = vi.fn();
const mcpServerSetEnabled = vi.fn();
const mcpServerRotateToken = vi.fn();
const copyText = vi.fn();

vi.mock("@/lib/ipc", () => ({
  ipc: {
    mcpServerStatus: () => mcpServerStatus(),
    mcpServerSetEnabled: (enabled: boolean) => mcpServerSetEnabled(enabled),
    mcpServerRotateToken: () => mcpServerRotateToken(),
  },
}));
vi.mock("@/lib/platform", () => ({ isWeb: false }));
vi.mock("@/lib/transport", () => ({ listen: () => Promise.resolve(() => {}) }));
vi.mock("@/lib/clipboard", () => ({ copyText: (text: string) => copyText(text) }));

import "@/lib/i18n";
import { mcpToolRegistry } from "@ccgui/plugin-sdk";
import { McpServerSection, mcpServerConfig } from "./McpServerSection";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const TOKEN = "a".repeat(60) + "9f3c";
const OFF = {
  enabled: false,
  running: false,
  url: "http://127.0.0.1:14300/mcp",
  token: "",
  clients: [],
  startError: null,
};
const ON = { ...OFF, enabled: true, running: true, token: TOKEN };

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  mcpServerStatus.mockReset().mockResolvedValue(OFF);
  mcpServerSetEnabled.mockReset().mockResolvedValue(ON);
  mcpServerRotateToken.mockReset().mockResolvedValue({ ...ON, token: "b".repeat(60) + "0000" });
  copyText.mockReset().mockResolvedValue(true);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render() {
  await act(async () => {
    root.render(<McpServerSection />);
  });
}

function button(text: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll("button")].find(
    (candidate) => candidate.textContent?.trim() === text,
  );
  if (!found) throw new Error(`no button ${text}`);
  return found;
}

async function turnOn() {
  const toggle = container.querySelector<HTMLInputElement>('input[role="switch"]');
  await act(async () => {
    toggle?.click();
  });
}

describe("McpServerSection", () => {
  it("turns the server on from the switch and shows its address and masked token", async () => {
    await render();
    expect(container.textContent).not.toContain("127.0.0.1:14300/mcp");

    await turnOn();

    expect(mcpServerSetEnabled).toHaveBeenCalledWith(true);
    expect(container.textContent).toContain("http://127.0.0.1:14300/mcp");
    expect(container.textContent).toContain("••••••••9f3c");
    expect(container.textContent).not.toContain(TOKEN);
    expect([...container.querySelectorAll("code")].map((row) => row.textContent)).toEqual([
      "open_pr_worktree", "create_worktree", "start_session", "send_message", "wait_session", "stop_session",
    ]);
    expect(container.textContent).toContain("base_ref");
  });

  it("copies the config with the token under the ccgui key", async () => {
    await render();
    await turnOn();

    await act(async () => {
      button("复制配置").click();
    });

    const copied = JSON.parse(copyText.mock.calls[0][0]);
    expect(copied.mcpServers.ccgui).toEqual({
      type: "http",
      url: "http://127.0.0.1:14300/mcp",
      headers: { Authorization: `Bearer ${TOKEN}` },
    });
    expect(container.textContent).toContain("已复制");
  });

  it("asks before regenerating the token", async () => {
    await render();
    await turnOn();

    await act(async () => {
      button("重新生成").click();
    });
    expect(mcpServerRotateToken).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("旧凭证立刻失效");

    const confirm = [...document.body.querySelectorAll("button")].filter(
      (candidate) => candidate.textContent?.trim() === "重新生成",
    );
    await act(async () => {
      confirm[confirm.length - 1].click();
    });

    expect(mcpServerRotateToken).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("••••••••0000");
  });

  it("says in words when the port is taken", async () => {
    mcpServerSetEnabled.mockRejectedValue("port_in_use: 14300: Address already in use");
    await render();

    await turnOn();

    expect(container.querySelector('[role="alert"]')?.textContent).toContain("端口 14300 被占用了");
  });

  it("says why it did not come back on at launch", async () => {
    mcpServerStatus.mockResolvedValue({ ...OFF, enabled: true, startError: "port_in_use: 14300: busy" });
    await render();

    expect(container.querySelector('[role="alert"]')?.textContent).toContain("端口 14300 被占用了");
  });

  it("lists the tools plugins offer with the plugin they come from", async () => {
    mcpServerStatus.mockResolvedValue(ON);
    const dispose = mcpToolRegistry.register({
      id: "plugin:github-tasks:mark_pr",
      name: "github-tasks__mark_pr",
      pluginName: "Git 任务管理",
      description: "Mark a PR as needing changes",
      inputSchema: { type: "object" },
      run: () => Promise.resolve(null),
    });
    await render();

    expect(container.textContent).toContain("github-tasks__mark_pr");
    expect(container.textContent).toContain("Mark a PR as needing changes");
    expect(container.textContent).toContain("来自插件「Git 任务管理」");
    act(() => dispose());
  });

  it("lists connected apps", async () => {
    mcpServerStatus.mockResolvedValue({
      ...ON,
      clients: [{ name: "nengyongbot", version: "1.0.0", lastSeenAt: Date.now() }],
    });
    await render();

    expect(container.textContent).toContain("nengyongbot 1.0.0");
  });

  it("ages the last connection label without polling server status", async () => {
    vi.useFakeTimers();
    try {
      mcpServerStatus.mockResolvedValue({
        ...ON,
        clients: [{ name: "client", version: "", lastSeenAt: Date.now() }],
      });
      await render();
      expect(container.textContent).toContain("上次连上：刚刚");
      act(() => { vi.advanceTimersByTime(60_000); });
      expect(container.textContent).toContain("上次连上：1分钟");
      expect(mcpServerStatus).toHaveBeenCalledTimes(1);
    } finally {
      act(() => root.render(null));
      vi.useRealTimers();
    }
  });
});

describe("mcpServerConfig", () => {
  it("builds an http entry other apps can paste", () => {
    const config = JSON.parse(mcpServerConfig({ url: "http://127.0.0.1:14300/mcp", token: "t" }));
    expect(config).toEqual({
      mcpServers: {
        ccgui: { type: "http", url: "http://127.0.0.1:14300/mcp", headers: { Authorization: "Bearer t" } },
      },
    });
  });
});
