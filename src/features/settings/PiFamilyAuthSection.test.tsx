import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { CLI_CONFIG_CHANGED_EVENT } from "./providers";

const mocks = vi.hoisted(() => ({
  authList: vi.fn(),
  modelsRead: vi.fn(),
  modelsWrite: vi.fn(),
  saveKey: vi.fn(),
  terminalWrite: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    piFamilyAuthList: mocks.authList,
    piFamilyModelsConfigRead: mocks.modelsRead,
    piFamilyModelsConfigWrite: mocks.modelsWrite,
    piFamilyAuthSetApiKey: mocks.saveKey,
    terminalHostInfo: async (_id: string, engine: string) => ({
      platform: "macos", shellPath: "/bin/zsh", authExecutable: `/opt/bin/${engine}`,
    }),
    terminalWrite: mocks.terminalWrite,
  },
}));
vi.mock("react-router-dom", () => ({ useNavigate: () => mocks.navigate }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ active: { workspacePath: "/fixture" } }) },
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: {
    getState: () => ({
      open: true, newTab: vi.fn(), closeTab: vi.fn(),
      activeByWorkspace: { "/fixture": "fixture" },
    }),
  },
}));
vi.mock("@/features/terminal/sessions", () => ({
  ensureTerminalOutputListener: vi.fn(),
  hasTerminalSession: () => true,
  getOpenedTerminal: () => ({ instanceId: "auth-pty" }),
  terminalBacklog: () => mocks.terminalWrite.mock.calls.length
    ? "prompt\r\npi v0.65.0\r\n/ for commands"
    : "prompt",
}));

import { PiFamilyAuthSection } from "./PiFamilyAuthSection";

void i18n;
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root | null;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  mocks.saveKey.mockReset();
  mocks.navigate.mockReset();
  mocks.terminalWrite.mockReset().mockResolvedValue(undefined);
  mocks.authList.mockReset().mockResolvedValue({
    store: { path: "/home/u/.pi/agent/auth.json", kind: "authJson", exists: true },
    providers: [],
    oauthProviders: [],
  });
  mocks.modelsRead.mockReset().mockResolvedValue({
    file: { path: "/home/u/.pi/agent/models.json", format: "json", exists: false },
    text: null,
    template: "{}",
    providers: [],
    parseError: null,
  });
});

afterEach(async () => {
  if (root) await act(async () => root!.unmount());
  root = null;
  container.remove();
});

describe("PiFamilyAuthSection credential reads", () => {
  it("reads the credential store on mount but not on window focus", async () => {
    root = createRoot(container);
    await act(async () => root!.render(<PiFamilyAuthSection engine="pi" openCustomEditorSignal={0} />));
    expect(mocks.authList).toHaveBeenCalledTimes(1);

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
      window.dispatchEvent(new Event("focus"));
    });
    expect(mocks.authList).toHaveBeenCalledTimes(1);
  });

  function render(engine: "pi" | "omp", signal = 0) {
    root ??= createRoot(container);
    return act(async () => {
      root!.render(<PiFamilyAuthSection engine={engine} openCustomEditorSignal={signal} />);
    });
  }

  function setInput(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!;
    act(() => {
      setter.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  function button(key: string) {
    return [...container.querySelectorAll("button")].find((btn) => btn.textContent === i18n.t(key))!;
  }

  it.each(["pi", "omp"] as const)("checks %s logout only on returning to its enabled settings page", async engine => {
    vi.useFakeTimers();
    const changed = vi.fn();
    window.addEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
    try {
      const subscribed = {
        store: { path: "/fixture/auth" }, providers: [], oauthProviders: ["openai-codex"],
      };
      mocks.authList.mockResolvedValueOnce(subscribed);
      await render(engine);
      act(() => button(engine === "pi" ? "settings.piAuthGoToLogout" : "settings.piAuthLogout").click());
      const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
        .find(btn => btn.textContent === i18n.t(engine === "pi" ? "settings.piAuthGoToLogout" : "settings.piAuthLogout"))!;
      await act(async () => {
        confirm.click();
        await vi.advanceTimersByTimeAsync(1000);
      });
      expect(mocks.navigate).toHaveBeenCalledWith("/");
      act(() => root!.render(null));
      await vi.advanceTimersByTimeAsync(61_000);
      expect(mocks.terminalWrite.mock.calls).toEqual(engine === "pi" ? [
        ["fixture", "'/opt/bin/pi'\r", "auth-pty"],
        ["fixture", "/logout\r", "auth-pty"],
      ] : [
        ["fixture", "'/opt/bin/omp' 'auth-broker' 'logout' 'openai-codex'\r", "auth-pty"],
      ]);
      expect(mocks.authList).toHaveBeenCalledTimes(1);
      expect(changed).not.toHaveBeenCalled();
      await render(engine === "pi" ? "omp" : "pi");
      mocks.authList.mockRejectedValueOnce(new Error("read failed"));
      await render(engine);
      expect(changed).not.toHaveBeenCalled();
      act(() => root!.render(null));
      mocks.authList.mockResolvedValueOnce(subscribed);
      await render(engine);
      expect(changed).not.toHaveBeenCalled();
      act(() => root!.render(null));
      await render(engine);
      expect(changed).toHaveBeenCalledTimes(1);
      expect(mocks.authList).toHaveBeenCalledTimes(5);
      act(() => root!.render(null));
      await render(engine);
      expect(changed).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
      vi.useRealTimers();
    }
  });

  it("will not reopen an outdated provider file if a post-save refresh fails", async () => {
    await render("pi");
    await render("pi", 1);
    setInput(container.querySelector("textarea")!, '{"providers":{"new":{}}}');
    mocks.authList.mockRejectedValueOnce(new Error("refresh failed"));
    mocks.modelsWrite.mockResolvedValueOnce(undefined);
    await act(async () => button("settings.piAuthSave").click());
    expect(mocks.modelsWrite).toHaveBeenCalledTimes(1);
    await render("pi", 2);
    expect(container.querySelector("textarea")).toBeNull();
    expect(container.textContent).toContain("refresh failed");
  });

  it("never replaces the current engine with a late snapshot", async () => {
    const pending = Promise.withResolvers<unknown>();
    mocks.authList.mockReturnValueOnce(pending.promise);
    await render("omp");
    await render("pi");
    await act(async () => {
      pending.resolve({ store: { path: "/fixture/omp.db" }, providers: [], oauthProviders: [] });
    });
    expect(container.textContent).not.toContain("/fixture/omp.db");
    expect(container.textContent).toContain("/home/u/.pi/agent/auth.json");
  });

  it("waits for the config when the edit signal arrives during load and consumes it once", async () => {
    const pending = Promise.withResolvers<unknown>();
    mocks.modelsRead.mockReturnValueOnce(pending.promise);
    await render("pi");
    await render("pi", 1);
    await act(async () => {
      pending.resolve({
        file: { path: "/fixture/models.json", format: "json", exists: true },
        text: '{"providers": {}}', template: "{}", providers: [],
      });
    });
    const editor = container.querySelector("textarea")!;
    expect(editor.value).toBe('{"providers": {}}');
    setInput(editor, '{"editing": true}');
    await render("pi", 1);
    expect(editor.value).toBe('{"editing": true}');
    expect(mocks.modelsRead).toHaveBeenCalledTimes(1);
  });

  it("clears a revealed key when search hides its row", async () => {
    await render("pi");
    act(() => button("settings.piAuthSetKey").click());
    const input = container.querySelector<HTMLInputElement>('input[id^="pi-family-auth-key-"]')!;
    setInput(input, "fixture");
    act(() => input.parentElement!.querySelector("button")!.click());
    expect(input.type).toBe("text");
    const search = container.querySelector<HTMLInputElement>('input[placeholder="' + i18n.t("settings.piAuthSearchPlaceholder") + '"]')!;
    setInput(search, "not-an-existing-provider");
    setInput(search, "");
    expect(container.querySelector('input[id^="pi-family-auth-key-"]')).toBeNull();
    expect(mocks.saveKey).not.toHaveBeenCalled();
  });

  it("does not re-read credentials when the page closes before a key write resolves", async () => {
    const pending = Promise.withResolvers<void>();
    mocks.saveKey.mockReturnValueOnce(pending.promise);
    await render("pi");
    act(() => button("settings.piAuthSetKey").click());
    const input = container.querySelector<HTMLInputElement>('input[id^="pi-family-auth-key-"]')!;
    setInput(input, "fixture");
    act(() => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(mocks.saveKey).toHaveBeenCalledTimes(1);
    act(() => root!.render(null));
    await act(async () => { pending.resolve(); });
    expect(mocks.authList).toHaveBeenCalledTimes(1);
    expect(mocks.modelsRead).toHaveBeenCalledTimes(1);
  });

  it("keeps the Pi subscription and draft when an OAuth entry blocks a key write", async () => {
    const message = "[PI_FAMILY_AUTH_OAUTH_MANAGED] anthropic is an OAuth credential managed by pi itself; run `pi /logout` in a terminal";
    mocks.authList.mockResolvedValueOnce({
      store: { path: "/fixture/auth.json" }, providers: [], oauthProviders: ["anthropic"],
    });
    mocks.saveKey.mockRejectedValueOnce(message);
    await render("pi");
    act(() => button("settings.piAuthSetKey").click());
    const input = container.querySelector<HTMLInputElement>("#pi-family-auth-key-anthropic")!;
    setInput(input, "fixture");
    await act(async () => button("settings.piAuthSave").click());
    expect(mocks.saveKey).toHaveBeenCalledExactlyOnceWith("pi", "anthropic", "fixture");
    expect(mocks.authList).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(message);
    expect(input.isConnected).toBe(true);
    expect(input.value).toBe("fixture");
    expect(input.type).toBe("password");
    expect(button("settings.piAuthGoToLogout")).toBeDefined();
  });
});
