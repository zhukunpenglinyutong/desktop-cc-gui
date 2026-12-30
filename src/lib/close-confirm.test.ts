import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// Mirrors EXIT_REQUESTED_EVENT in src-tauri/src/quit_guard.rs.
const EXIT_REQUESTED_EVENT = "app://exit-requested";
const env = vi.hoisted(() => ({ isMac: false, isWeb: false }));
const transport = vi.hoisted(() => ({
  invoke: vi.fn(async (_name: string, _args: unknown) => {}),
  listeners: new Map<string, () => void>(),
}));
const windows = vi.hoisted(() => ({
  closeHandlers: new Set<(event: { preventDefault: () => void }) => void>(),
  destroy: vi.fn(async () => {}),
}));

vi.mock("./transport", () => ({
  get isWeb() { return env.isWeb; },
  invoke: transport.invoke,
  listen: (name: string, cb: () => void) => {
    transport.listeners.set(name, cb);
    return Promise.resolve(() => transport.listeners.delete(name));
  },
}));
vi.mock("./platform", () => ({
  get IS_MAC() { return env.isMac; },
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: (cb: (event: { preventDefault: () => void }) => void) => {
      windows.closeHandlers.add(cb);
      return Promise.resolve(() => windows.closeHandlers.delete(cb));
    },
    destroy: windows.destroy,
  }),
}));

let confirm: typeof import("./close-confirm");

let dispose: (() => void) | undefined;

function install() {
  dispose = confirm.installCloseConfirm() ?? dispose;
}

function uninstall() {
  dispose?.();
  dispose = undefined;
}

afterEach(uninstall);

beforeEach(async () => {
  env.isMac = false;
  env.isWeb = false;
  transport.listeners.clear();
  transport.invoke.mockReset();
  windows.closeHandlers.clear();
  windows.destroy.mockReset();
  vi.resetModules();
  confirm = await import("./close-confirm");
});

function closeWindow() {
  const event = { preventDefault: vi.fn() };
  for (const handler of windows.closeHandlers) handler(event);
  expect(event.preventDefault).toHaveBeenCalledTimes(1);
  expect(confirm.closeConfirmPending()).toBe(false);
  expect(windows.destroy).not.toHaveBeenCalled();
}

function requestQuit() {
  transport.listeners.get(EXIT_REQUESTED_EVENT)?.();
  expect(confirm.closeConfirmPending()).toBe(true);
}

describe("main window close and quit", () => {
  it.each([true, false])("leaves X to the native host without a quit prompt (macOS=%s)", (isMac) => {
    env.isMac = isMac;
    install();
    expect(transport.invoke).toHaveBeenCalledTimes(isMac ? 0 : 1);
    closeWindow();
    closeWindow();
    requestQuit();
    closeWindow();
    // A late answer to the dismissed prompt cannot kill the hidden app.
    confirm.confirmAppClose();
    expect(windows.destroy).not.toHaveBeenCalled();
    requestQuit();
    confirm.confirmAppClose();
    confirm.confirmAppClose();
    expect(windows.destroy).toHaveBeenCalledTimes(1);
    expect(confirm.closeConfirmPending()).toBe(false);
  });

  it("a cancel keeps the app running", () => {
    install();
    requestQuit();
    confirm.cancelAppClose();
    expect(windows.destroy).not.toHaveBeenCalled();
    expect(confirm.closeConfirmPending()).toBe(false);
  });

  it("subscribes once, coalesces repeated quits and cleans up even during setup", async () => {
    install();
    install();
    expect(windows.closeHandlers.size).toBe(1);
    const seen: boolean[] = [];
    confirm.subscribeCloseConfirm(() => seen.push(confirm.closeConfirmPending()));
    requestQuit();
    requestQuit();
    closeWindow();
    confirm.requestAppClose();
    expect(seen).toEqual([true, false, true]);
    uninstall();
    await Promise.resolve();
    expect(windows.closeHandlers.size).toBe(0);
    expect(transport.listeners.size).toBe(0);
  });

  it("updates tray labels in place until the main UI is unmounted", async () => {
    const { default: i18n } = await import("./i18n");
    await i18n.changeLanguage("zh");
    install();
    expect(transport.invoke).toHaveBeenCalledWith("configure_main_tray", {
      showLabel: "显示主窗口", quitLabel: "退出 CC GUI",
    });
    await i18n.changeLanguage("en");
    expect(transport.invoke).toHaveBeenLastCalledWith("configure_main_tray", {
      showLabel: "Show main window", quitLabel: "Quit CC GUI",
    });
    uninstall();
    await i18n.changeLanguage("ko");
    expect(transport.invoke).toHaveBeenCalledTimes(2);
  });

  it("keeps close and the command palette quit usable after tray setup fails", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      transport.invoke.mockRejectedValueOnce(new Error("no tray host"));
      install();
      await vi.waitFor(() => expect(warn).toHaveBeenCalledOnce());
      closeWindow();
      confirm.requestAppClose();
      expect(confirm.closeConfirmPending()).toBe(true);
      confirm.confirmAppClose();
      expect(windows.destroy).toHaveBeenCalledOnce();
    } finally {
      warn.mockRestore();
    }
  });

  it("stays out of the web-access browser bridge", () => {
    env.isWeb = true;
    install();
    confirm.requestAppClose();
    expect(confirm.closeConfirmPending()).toBe(false);
    expect(windows.closeHandlers.size).toBe(0);
    expect(transport.listeners.size).toBe(0);
    expect(transport.invoke).not.toHaveBeenCalled();
  });
});
