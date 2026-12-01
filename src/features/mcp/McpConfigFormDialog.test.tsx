import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { McpConfigEntry, McpConfigSource, McpCrudForm, McpServerInput } from "./types";

const api = vi.hoisted(() => ({ getRawEntry: vi.fn() }));

vi.mock("./api", () => ({ mcpApi: api }));

// Keeps the transport layer's module-scope subscription inert (no Tauri here).
vi.mock("@/lib/transport", () => ({
  isWeb: false,
  listen: async () => () => {},
}));

import "@/lib/i18n";
import { McpConfigFormDialog, McpDeleteConfirmDialog } from "./McpConfigFormDialog";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;
// jsdom lacks CSS.escape, which react-aria's listbox calls when a Select
// opens. Transport keys are plain words, so a minimal polyfill suffices.
if (typeof window.CSS === "undefined" || typeof window.CSS.escape !== "function") {
  const css = (window.CSS ?? {}) as { escape?: (value: string) => string };
  css.escape = (value: string) => value.replace(/[^a-zA-Z0-9_-]/g, (ch) => `\\${ch}`);
  window.CSS = css as typeof CSS;
}
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
} as unknown as typeof ResizeObserver;

function remoteEntry(): McpConfigEntry {
  return {
    id: "codex_user:api",
    engine: "codex",
    name: "api",
    source: "codex_user",
    scope: "user",
    workspaceFile: false,
    path: "/home/u/.codex/config.toml",
    format: "toml",
    enabled: true,
    transport: "http",
    command: null,
    argsCount: 0,
    url: "https://example.test/mcp",
    envKeys: [],
    headerKeys: ["X-Team"],
    writable: true,
    readonlyReason: null,
    version: "v1",
  };
}

describe("McpConfigFormDialog", () => {
  let host: HTMLDivElement;
  let root: Root;
  let onSubmit: Mock<(input: McpServerInput) => Promise<void>>;
  let onClose: Mock<() => void>;

  beforeEach(() => {
    api.getRawEntry.mockReset();
    onSubmit = vi.fn<(input: McpServerInput) => Promise<void>>().mockResolvedValue();
    onClose = vi.fn<() => void>();
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    document.body.innerHTML = "";
  });

  const render = async (
    mode: { kind: "create"; source: McpConfigSource } | { kind: "edit"; entry: McpConfigEntry },
    options: McpCrudForm = { transports: ["stdio", "http"], enabledOnCreate: true, workingDirectory: true },
  ) => {
    await act(async () => {
      root.render(
        <McpConfigFormDialog
          mode={mode.kind === "create"
            ? { ...mode, options, workspace: null, path: "/isolated/config" }
            : { ...mode, options, workspace: null }}
          onSubmit={onSubmit}
          onClose={onClose}
        />,
      );
    });
  };

  const textInputs = () =>
    Array.from(document.body.querySelectorAll<HTMLInputElement>('input[type="text"]'));
  const textareas = () =>
    Array.from(document.body.querySelectorAll<HTMLTextAreaElement>("textarea"));
  const button = (label: string) => {
    const found = Array.from(document.body.querySelectorAll("button")).find(
      (node) => node.textContent?.trim() === label,
    );
    if (!found) throw new Error(`no button "${label}"`);
    return found;
  };

  const type = async (
    node: HTMLInputElement | HTMLTextAreaElement,
    value: string,
  ) => {
    const proto =
      node instanceof HTMLTextAreaElement
        ? HTMLTextAreaElement.prototype
        : HTMLInputElement.prototype;
    await act(async () => {
      Object.getOwnPropertyDescriptor(proto, "value")!.set!.call(node, value);
      node.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };

  const press = async (element: Element) => {
    await act(async () => {
      for (const type of ["pointerdown", "mousedown", "mouseup", "click"]) {
        element.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }));
      }
    });
  };
  const options = () =>
    Array.from(document.body.querySelectorAll<HTMLElement>('[role="option"]'));

  it("确认后才读取并显示指定配置文件的原始值", async () => {
    const entry = remoteEntry();
    const path = "/isolated/actual/config.toml";
    api.getRawEntry.mockRejectedValueOnce({ code: "consent_required", message: path });
    api.getRawEntry.mockResolvedValueOnce({
      name: entry.name, transport: "http", command: "", args: [], cwd: "", env: [],
      url: entry.url, headers: [{ key: "Authorization", value: "example" }], enabled: true,
    });

    await render({ kind: "edit", entry });
    expect(api.getRawEntry).toHaveBeenCalledExactlyOnceWith(entry, null, null);
    expect(document.body.textContent).toContain(path);
    expect(textareas()).toHaveLength(0);
    await act(async () => button("读取配置").click());
    expect(api.getRawEntry).toHaveBeenLastCalledWith(entry, null, path);
    expect(textareas()[0].value).toBe("Authorization=example");
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("新建 stdio：空表单不可提交；参数按行拆分，环境变量按第一个 = 拆分", async () => {
    await render({ kind: "create", source: "codex_user" });
    expect((button("创建") as HTMLButtonElement).disabled).toBe(true);

    const [name, command] = textInputs();
    const [args, env] = textareas();
    await type(name, "  fs  ");
    await type(command, "npx");
    await type(args, "-y\n\n  @mcp/server-fs  \n");
    await type(env, "TOKEN=a=b \nEMPTY\n=ignored");
    expect((button("创建") as HTMLButtonElement).disabled).toBe(false);

    await act(async () => button("创建").click());

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({
      name: "fs",
      transport: "stdio",
      command: "npx",
      // 中间的空行是空参数；末尾多按的回车不算参数。
      args: ["-y", "", "  @mcp/server-fs  "],
      cwd: "",
      env: [
        { key: "TOKEN", value: "a=b " },
        { key: "EMPTY", value: "" },
      ],
      url: "",
      headers: [],
      enabled: true,
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("编辑远程服务：名称锁定，回显的旧 command 不会随提交带回", async () => {
    // 历史文件里可能同时留着 command 与 url；提交必须只保留 url 一侧。
    api.getRawEntry.mockResolvedValue({
      name: "api",
      transport: "http",
      command: "stale-cmd",
      args: ["--old"],
      cwd: "/tmp",
      env: [{ key: "OLD", value: "1" }],
      url: "https://example.test/mcp",
      headers: [{ key: "X-Team", value: "core" }],
      enabled: true,
    } satisfies McpServerInput);
    await render({ kind: "edit", entry: remoteEntry() });

    expect(api.getRawEntry).toHaveBeenCalledWith(remoteEntry(), null, null);
    const [name, url] = textInputs();
    expect(name.value).toBe("api");
    expect(name.disabled).toBe(true);
    expect(url.value).toBe("https://example.test/mcp");
    expect(textareas()[0].value).toBe("X-Team=core");

    await act(async () => button("保存修改").click());

    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({
        name: "api",
        transport: "http",
        command: "",
        args: [],
        cwd: "",
        env: [],
        url: "https://example.test/mcp",
        headers: [{ key: "X-Team", value: "core" }],
      }),
    );
  });

  it("提交失败：显示后端错误，弹窗保持打开以便修正", async () => {
    onSubmit.mockRejectedValue(new Error("配置文件已被外部修改，请刷新后重试"));
    await render({ kind: "create", source: "codex_user" });
    const [name, command] = textInputs();
    await type(name, "alpha");
    await type(command, "uvx");

    await act(async () => button("创建").click());

    expect(document.body.textContent).toContain("配置文件已被外部修改，请刷新后重试");
    expect(onClose).not.toHaveBeenCalled();
    expect((button("创建") as HTMLButtonElement).disabled).toBe(false);
  });

  it("读取原始配置失败：显示错误，不渲染可保存的空表单", async () => {
    api.getRawEntry.mockRejectedValue(new Error("配置文件中不存在 MCP 服务「api」"));
    await render({ kind: "edit", entry: remoteEntry() });

    expect(document.body.textContent).toContain("配置文件中不存在 MCP 服务「api」");
    expect(textInputs()).toHaveLength(0);
    expect((button("保存修改") as HTMLButtonElement).disabled).toBe(true);
  });

  it("原样保存保留空参数、首尾空格及多行环境变量", async () => {
    const raw = {
      name: "api", transport: "stdio", command: "npx", cwd: "", url: "",
      args: ["", " value ", ""],
      env: [{ key: "PRIVATE_KEY", value: "first\r\nsecond " }],
      headers: [], enabled: true,
    } satisfies McpServerInput;
    api.getRawEntry.mockResolvedValue(raw);
    await render({ kind: "edit", entry: remoteEntry() });
    expect(textareas()[1].readOnly).toBe(true);
    expect(textareas().every((element) => element.labels?.length === 1)).toBe(true);
    await act(async () => button("保存修改").click());
    expect(onSubmit).toHaveBeenCalledWith(raw);
  });

  it("未填写必填内容时显示原因", async () => {
    await render({ kind: "create", source: "codex_user" });
    await type(textInputs()[0], "api");
    expect(document.body.textContent).toContain("命令不能为空");
    expect(button("创建").disabled).toBe(true);
  });

  it("Claude 新建按原生启用规则展示，并提供 SSE 传输", async () => {
    await render({ kind: "create", source: "claude_user" }, {
      transports: ["stdio", "http", "sse"], enabledOnCreate: false, workingDirectory: false,
    });
    expect(document.querySelector('input[type="checkbox"]')).toBeNull();
    await press(button("命令（stdio）"));
    expect(options().map((option) => option.textContent?.trim())).toEqual([
      "命令（stdio）", "Streamable HTTP", "SSE",
    ]);
    expect(document.body.textContent).toContain("按 CLI 的默认规则");
  });

  it("用下拉切换传输方式，并可取消「创建后启用」", async () => {
    await render({ kind: "create", source: "codex_user" });
    await type(textInputs()[0], "remote");
    await press(button("命令（stdio）"));
    await press(options().find((option) => option.textContent?.trim() === "Streamable HTTP")!);
    const [, url] = textInputs();
    await type(url, "https://example.test/mcp");
    await act(async () => document.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
    await act(async () => button("创建").click());
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({
      name: "remote", transport: "http", url: "https://example.test/mcp", command: "", enabled: false,
    }));
  });

  it("后端原因码显示为本地化文案", async () => {
    onSubmit.mockRejectedValue(Object.assign(new Error("duplicate_name"), { code: "conflict" }));
    await render({ kind: "create", source: "codex_user" });
    await type(textInputs()[0], "alpha");
    await type(textInputs()[1], "uvx");
    await act(async () => button("创建").click());
    expect(document.body.textContent).toContain("此来源已有同名服务，请换一个名称。");
    expect(document.body.textContent).not.toContain("duplicate_name");

    api.getRawEntry.mockRejectedValue({ code: "format", message: "unsupported_field:args" });
    await act(async () => root.unmount());
    root = createRoot(host);
    await render({ kind: "edit", entry: remoteEntry() });
    expect(document.body.textContent).toContain("配置中的 args 无法用表单编辑，请直接修改配置文件。");
  });

  it("OpenCode 的远程条目回显地址并可以保存", async () => {
    const raw = { name: "api", transport: "http", command: "", args: [], cwd: "", env: [],
      url: "https://example.test/mcp", headers: [], enabled: false } satisfies McpServerInput;
    api.getRawEntry.mockResolvedValue(raw);
    await render({ kind: "edit", entry: { ...remoteEntry(), source: "opencode_user", engine: "opencode", transport: "remote" } }, {
      transports: ["stdio", "http"], enabledOnCreate: true, workingDirectory: false,
    });
    expect(textInputs().some((input) => input.value === raw.url)).toBe(true);
    await act(async () => button("保存修改").click());
    expect(onSubmit).toHaveBeenCalledWith(raw);
  });

  it("删除版本冲突在确认窗口内显示，关闭时请求刷新", async () => {
    const onConfirm = vi.fn().mockRejectedValue(Object.assign(new Error("stale"), { code: "conflict" }));
    await act(async () => {
      root.render(<McpDeleteConfirmDialog entry={remoteEntry()} onConfirm={onConfirm} onClose={onClose} />);
    });
    await act(async () => button("删除").click());
    expect(document.querySelector('[role="alert"]')?.textContent).toContain("配置已被修改");
    expect(button("删除").disabled).toBe(true);
    await act(async () => button("取消").click());
    expect(onClose).toHaveBeenCalledWith(true);
  });
});
