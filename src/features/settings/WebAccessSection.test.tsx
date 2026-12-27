import { queueSettingsEdit } from "./settings-write";
import { vi } from "vitest";

const { storage } = vi.hoisted(() => {
  const storage = new Map<string, string>();
  const localStorageMock = {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, val: string) => storage.set(key, String(val)),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
    key: (index: number) => Array.from(storage.keys())[index] ?? null,
    get length() {
      return storage.size;
    },
  };
  Object.defineProperty(globalThis, "localStorage", {
    value: localStorageMock,
    writable: true,
    configurable: true,
  });
  if (typeof globalThis.CSS === "undefined") {
    (globalThis as unknown as { CSS: { escape: (s: string) => string } }).CSS = {
      escape: (s: string) => s,
    };
  } else if (!globalThis.CSS.escape) {
    globalThis.CSS.escape = (s: string) => s;
  }
  return { storage };
});

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

const webAccessStatus = vi.fn();
const webAccessStart = vi.fn();
const webAccessStop = vi.fn();
const webAccessRotateToken = vi.fn();
const getAppSettings = vi.fn();
const updateAppSettings = vi.fn();

vi.mock("@/lib/ipc", () => ({
  ipc: {
    webAccessStatus: () => webAccessStatus(),
    webAccessStart: () => webAccessStart(),
    webAccessStop: () => webAccessStop(),
    webAccessRotateToken: () => webAccessRotateToken(),
    getAppSettings: () => getAppSettings(),
    refreshAppSettings: () => getAppSettings(),
    updateAppSettings: (settings: unknown) => updateAppSettings(settings),
  },
}));

vi.mock("./WebWanPane", () => ({ WebWanPane: () => <div>WAN</div> }));

vi.mock("@/lib/platform", () => ({
  isWeb: false,
}));

import "@/lib/i18n";
import { WebAccessSection } from "./WebAccessSection";
import {
  WEB_ACCESS_AUTO_START_KEY,
  WEB_ACCESS_SELECTED_IP_KEY,
} from "./web-access-keys";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  storage.clear();
  webAccessStatus.mockReset().mockResolvedValue(null);
  webAccessStart.mockReset();
  webAccessStop.mockReset().mockResolvedValue(undefined);
  getAppSettings.mockReset().mockResolvedValue({ webAccessAutoStart: false });
  updateAppSettings.mockReset().mockResolvedValue(undefined);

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
    root.render(<WebAccessSection />);
  });
}

describe("WebAccessSection", () => {
  it("renders stopped state and auto-start toggle when not running", async () => {
    await render();

    expect(container.textContent).toContain("已停止");
    expect(container.textContent).toContain("启动 Web 访问");
    expect(container.textContent).toContain("随应用自动开启");

    const autoStartSwitch = container.querySelector<HTMLInputElement>(
      `input[role="switch"]`,
    );
    expect(autoStartSwitch).toBeTruthy();
    expect(autoStartSwitch?.checked).toBe(false);
  });

  it("toggles auto-start and persists to storage and app settings", async () => {
    await render();

    const autoStartSwitch = container.querySelector<HTMLInputElement>(
      `input[role="switch"]`,
    );
    expect(autoStartSwitch).toBeTruthy();

    await act(async () => {
      autoStartSwitch?.click();
    });

    expect(storage.get(WEB_ACCESS_AUTO_START_KEY)).toBe("1");
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ webAccessAutoStart: true }),
    );
  });

  it("renders IP selector and updates display URL when running with multiple IPs", async () => {
    webAccessStatus.mockResolvedValue({
      url: "http://192.168.1.100:7316/?token=mock-token",
      port: 7316,
      token: "mock-token",
      lanIp: "192.168.1.100",
      availableIps: [
        { ip: "192.168.1.100", label: "192.168.1.100 (Wi-Fi)" },
        { ip: "100.88.99.11", label: "100.88.99.11 (Tailscale)" },
        { ip: "127.0.0.1", label: "127.0.0.1 (Localhost)" },
      ],
    });

    await render();

    expect(container.textContent).toContain("运行中");
    expect(container.textContent).toContain("停止");
    expect(container.textContent).toContain("访问 IP / 网卡");
    expect(container.textContent).toContain("http://192.168.1.100:7316/?token=mock-token");

    const selectTrigger = container.querySelector("button[aria-haspopup='listbox']");
    expect(selectTrigger).toBeTruthy();
  });

  it("changes display URL when selecting a different IP from the dropdown", async () => {
    webAccessStatus.mockResolvedValue({
      url: "http://192.168.1.100:7316/?token=mock-token",
      port: 7316,
      token: "mock-token",
      lanIp: "192.168.1.100",
      availableIps: [
        { ip: "192.168.1.100", label: "192.168.1.100 (Wi-Fi)" },
        { ip: "100.88.99.11", label: "100.88.99.11 (Tailscale)" },
      ],
    });

    await render();

    const trigger = container.querySelector("button[aria-haspopup='listbox']");
    expect(trigger).toBeTruthy();

    await act(async () => {
      trigger?.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    });

    const options = Array.from(document.querySelectorAll("[role='option']"));
    const tailscaleOption = options.find((opt) => opt.textContent?.includes("Tailscale"));
    expect(tailscaleOption).toBeTruthy();

    await act(async () => {
      tailscaleOption?.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    });

    expect(container.textContent).toContain("http://100.88.99.11:7316/?token=mock-token");
    expect(storage.get(WEB_ACCESS_SELECTED_IP_KEY)).toBe("100.88.99.11");
  });

  it("remembers previously selected IP from localStorage", async () => {
    storage.set(WEB_ACCESS_SELECTED_IP_KEY, "100.88.99.11");

    webAccessStatus.mockResolvedValue({
      url: "http://192.168.1.100:7316/?token=mock-token",
      port: 7316,
      token: "mock-token",
      lanIp: "192.168.1.100",
      availableIps: [
        { ip: "192.168.1.100", label: "192.168.1.100 (Wi-Fi)" },
        { ip: "100.88.99.11", label: "100.88.99.11 (Tailscale)" },
      ],
    });

    await render();

    expect(container.textContent).toContain("http://100.88.99.11:7316/?token=mock-token");
  });

  it("stops running when clicking the stop button", async () => {
    webAccessStatus.mockResolvedValue({
      url: "http://192.168.1.100:7316/?token=mock-token",
      port: 7316,
      token: "mock-token",
      lanIp: "192.168.1.100",
      availableIps: [{ ip: "192.168.1.100", label: "192.168.1.100" }],
    });

    await render();

    const stopButton = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "停止",
    );
    expect(stopButton).toBeTruthy();

    await act(async () => {
      stopButton?.click();
    });

    expect(webAccessStop).toHaveBeenCalled();
    expect(container.textContent).toContain("已停止");
  });

  it("renders port and token inputs and updates settings on change", async () => {
    getAppSettings.mockResolvedValue({
      webAccessAutoStart: false,
      webAccessPort: 14200,
      webAccessToken: "test-token-12345",
    });

    await render();

    expect(container.textContent).toContain("服务端口");
    expect(container.textContent).toContain("访问凭证 (Token)");

    const portInput = container.querySelector<HTMLInputElement>(
      `input[aria-label="服务端口"]`,
    );
    expect(portInput?.value).toBe("14200");

    const tokenInput = container.querySelector<HTMLInputElement>(
      `input[aria-label="访问凭证 (Token)"]`,
    );
    expect(tokenInput?.value).toBe("test-token-12345");
  });

  it("allows rotating token and shows restart notice when running", async () => {
    webAccessRotateToken.mockResolvedValue("new-token-67890");
    webAccessStatus.mockResolvedValue({
      url: "http://192.168.1.100:7316/?token=mock-token",
      port: 7316,
      token: "mock-token",
      lanIp: "192.168.1.100",
      availableIps: [{ ip: "192.168.1.100", label: "192.168.1.100" }],
    });

    await render();

    const rotateBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent?.includes("重新生成"),
    );
    expect(rotateBtn).toBeTruthy();

    await act(async () => {
      rotateBtn?.click();
    });

    expect(webAccessRotateToken).toHaveBeenCalled();
    expect(container.textContent).toContain("配置已保存，需重启服务以应用新端口或凭证");
    expect(container.textContent).toContain("立即重启服务");
  });

  // React controlled inputs ignore direct value assignment; drive them with
  // the native setter + input event, and blur via focusout (React's onBlur).
  function setInputValue(input: HTMLInputElement, value: string) {
    const nativeSetter = Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      "value",
    )!.set!;
    nativeSetter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }

  it("treats port 0 as auto assign, never clamps it to port 1", async () => {
    await render();

    const portInput = container.querySelector<HTMLInputElement>(
      `input[aria-label="服务端口"]`,
    );
    expect(portInput).toBeTruthy();

    await act(async () => {
      setInputValue(portInput!, "0");
    });
    await act(async () => {
      portInput!.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
    });

    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ webAccessPort: null }),
    );
    expect(updateAppSettings).not.toHaveBeenCalledWith(
      expect.objectContaining({ webAccessPort: 1 }),
    );
    expect(portInput!.value).toBe("");
  });

  it("rejects a custom token shorter than 16 characters", async () => {
    await render();

    const tokenInput = container.querySelector<HTMLInputElement>(
      `input[aria-label="访问凭证 (Token)"]`,
    );
    expect(tokenInput).toBeTruthy();

    await act(async () => {
      setInputValue(tokenInput!, "abc");
    });
    await act(async () => {
      tokenInput!.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
    });

    expect(updateAppSettings).not.toHaveBeenCalledWith(
      expect.objectContaining({ webAccessToken: "abc" }),
    );
    expect(container.textContent).toContain("访问凭证太短");
  });
});

const running = { port: 14200, token: "abcdefghijklmnop", lanIp: "127.0.0.1" };
const action = (text: string) => [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === text)!;

it("keeps a completed start when an older status read returns stopped", async () => {
  const old = Promise.withResolvers<null>();
  webAccessStatus.mockReturnValueOnce(old.promise);
  webAccessStart.mockResolvedValue(running);
  await render();
  await act(async () => action("启动 Web 访问").click());
  await act(async () => old.resolve(null));
  expect(container.textContent).toContain("运行中");
});

it("clears the live URL when restart stops successfully but start fails", async () => {
  webAccessStatus.mockResolvedValue(running);
  getAppSettings.mockResolvedValue({ webAccessPort: 15300 });
  webAccessStart.mockRejectedValueOnce(new Error("port busy"));
  await render();
  await act(async () => action("立即重启服务").click());
  expect(container.textContent).toContain("port busy");
  expect(container.textContent).toContain("已停止");
  expect(container.textContent).not.toContain(running.token);
});

it("does not start after leaving the page while restart is stopping", async () => {
  const stopped = Promise.withResolvers<void>();
  webAccessStatus.mockResolvedValue(running);
  getAppSettings.mockResolvedValue({ webAccessPort: 15300 });
  webAccessStop.mockReturnValueOnce(stopped.promise);
  await render();
  await act(async () => action("立即重启服务").click());
  await act(async () => root.render(null));
  await act(async () => stopped.resolve());
  expect(webAccessStart).not.toHaveBeenCalled();
});

it("does not confirm a port change before the settings write succeeds", async () => {
  webAccessStatus.mockResolvedValue(running);
  const result = Promise.withResolvers<void>();
  updateAppSettings.mockReturnValueOnce(result.promise);
  await render();
  const input = container.querySelector<HTMLInputElement>('input[aria-label="服务端口"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "15555");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => { input.dispatchEvent(new FocusEvent("focusout", { bubbles: true })); });
  expect(updateAppSettings).toHaveBeenCalled();
  const pending = container.textContent;
  await act(async () => result.resolve());
  expect(pending).not.toContain("配置已保存");
  expect(container.textContent).toContain("配置已保存");
});

it("rolls back autostart on read failure without caching the rejected draft", async () => {
  await render();
  const toggle = container.querySelector<HTMLInputElement>('input[role="switch"]')!;
  getAppSettings.mockRejectedValueOnce(new Error("read failed"));
  await act(async () => toggle.click());
  expect(toggle.checked).toBe(false);
  expect(storage.get(WEB_ACCESS_AUTO_START_KEY)).toBe("0");
  expect(container.textContent).toContain("read failed");
});

it("keeps a rotated token when the initial settings arrive later", async () => {
  const settings = Promise.withResolvers<{ webAccessToken: string }>();
  getAppSettings.mockReturnValueOnce(settings.promise);
  webAccessRotateToken.mockResolvedValue("rotated-token-for-fixture");
  await render();
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("重新生成"))!.click());
  await act(async () => settings.resolve({ webAccessToken: "initial-token-for-fixture" }));
  expect(container.querySelector<HTMLInputElement>('input[aria-label="访问凭证 (Token)"]')?.value).toBe("rotated-token-for-fixture");
});

it("commits a port only once for Enter and ignores IME confirmation", async () => {
  await render();
  const field = container.querySelector<HTMLInputElement>('input[aria-label="服务端口"]')!;
  await act(async () => {
    field.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, "15000");
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const enter = async (keyCode: number) => {
    await act(async () => {
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode, bubbles: true }));
    });
  };
  await enter(229);
  expect(updateAppSettings).not.toHaveBeenCalled();
  await enter(13);
  await act(async () => field.blur());
  expect(updateAppSettings).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ webAccessPort: 15000 }),
  );
});

it("does not resume an old LAN restart when returning from WAN", async () => {
  storage.set("ccgui-next.webWanRiskAccepted", "1");
  const stopped = Promise.withResolvers<void>();
  webAccessStatus.mockResolvedValue(running);
  getAppSettings.mockResolvedValue({ webAccessPort: 15300 });
  webAccessStop.mockReturnValueOnce(stopped.promise);
  await render();
  await act(async () => action("立即重启服务").click());
  await act(async () => action("外网访问").click());
  await act(async () => action("内网访问").click());
  await act(async () => stopped.resolve());
  expect(webAccessStart).not.toHaveBeenCalled();
});

it.each([
  ["服务端口", "17000", { webAccessPort: 17000 }],
  ["访问凭证 (Token)", "valid-token-for-fixture", { webAccessToken: "valid-token-for-fixture" }],
] as const)("persists %s after blurring and leaving during the settings read", async (label, value, patch) => {
  const read = Promise.withResolvers<object>();
  await render();
  const field = container.querySelector<HTMLInputElement>('input[aria-label="' + label + '"]')!;
  await act(async () => {
    field.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  getAppSettings.mockReturnValueOnce(read.promise);
  await act(async () => field.blur());
  await act(async () => root.render(null));
  await act(async () => read.resolve({}));
  expect(updateAppSettings).toHaveBeenCalledExactlyOnceWith(expect.objectContaining(patch));
});

it("persists an accepted auto-start toggle and updates local storage after closing", async () => {
  const read = Promise.withResolvers<object>();
  await render();
  getAppSettings.mockReturnValueOnce(read.promise);
  await act(async () => container.querySelector<HTMLInputElement>('input[role="switch"]')!.click());
  await act(async () => root.render(null));
  await act(async () => read.resolve({}));
  expect(updateAppSettings).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ webAccessAutoStart: true }),
  );
  expect(storage.get(WEB_ACCESS_AUTO_START_KEY)).toBe("1");
});

it("finishes an explicit LAN token rotation after leaving while queued", async () => {
  const previous = Promise.withResolvers<void>();
  webAccessRotateToken.mockReset().mockResolvedValue("fresh-token-for-fixture");
  await render();
  const blocking = queueSettingsEdit(() => previous.promise);
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("重新生成"))!.click());
  await act(async () => root.render(null));
  await act(async () => {
    previous.resolve();
    await blocking;
  });
  expect(webAccessRotateToken).toHaveBeenCalledOnce();
});

async function blurPort(value?: string) {
  const field = container.querySelector<HTMLInputElement>('input[aria-label="服务端口"]')!;
  await act(async () => {
    field.focus();
    if (value !== undefined) {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    }
  });
  await act(async () => field.blur());
}

it("keeps an untouched port out of the write queue, including during initial load", async () => {
  const initial = Promise.withResolvers<object>();
  getAppSettings.mockReturnValueOnce(initial.promise);
  await render();
  await blurPort();
  await act(async () => initial.resolve({ webAccessPort: 15000 }));
  expect(updateAppSettings).not.toHaveBeenCalled();
  expect(container.querySelector<HTMLInputElement>('input[aria-label="服务端口"]')?.value).toBe("15000");
  await blurPort();
  expect(updateAppSettings).not.toHaveBeenCalled();
});

it.each(["success", "failure", "leave"])("accepts one click after port blur and waits for a confirmed save (%s)", async (mode) => {
  const write = Promise.withResolvers<void>();
  updateAppSettings.mockReturnValueOnce(write.promise);
  webAccessStart.mockResolvedValue(running);
  await render();
  await blurPort("14200");
  const button = action("启动 Web 访问");
  const disabled = button.disabled;
  await act(async () => button.click());
  expect(webAccessStart).not.toHaveBeenCalled();
  if (mode === "leave") await act(async () => root.render(null));
  await act(async () => {
    if (mode === "failure") write.reject(new Error("save failed"));
    else write.resolve();
  });
  expect(disabled).toBe(false);
  expect(webAccessStart).toHaveBeenCalledTimes(mode === "success" ? 1 : 0);
  if (mode === "failure") expect(container.textContent).toContain("save failed");
});

it("can stop the active bridge without waiting for a port edit", async () => {
  const write = Promise.withResolvers<void>();
  webAccessStatus.mockResolvedValue(running);
  updateAppSettings.mockReturnValueOnce(write.promise);
  await render();
  await blurPort("15300");
  await act(async () => action("停止").click());
  const stopped = webAccessStop.mock.calls.length;
  await act(async () => write.resolve());
  expect(stopped).toBe(1);
  expect(container.textContent).toContain("已停止");
});

it("round-trips custom LAN tokens through the URL read by the browser", async () => {
  const token = "plus+hash#amp&percent%20";
  webAccessStatus.mockResolvedValue({ ...running, token });
  await render();
  const url = container.querySelector<HTMLElement>('span[title^="http"]')!.title;
  expect(new URL(url).searchParams.get("token")).toBe(token);
});

it("keeps a token failure across a port save and accepts a retry before starting", async () => {
  updateAppSettings.mockRejectedValueOnce(new Error("token write failed"));
  webAccessStart.mockResolvedValue(running);
  await render();
  const field = container.querySelector<HTMLInputElement>('input[aria-label="访问凭证 (Token)"]')!;
  await act(async () => {
    field.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, running.token);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => field.blur());
  await blurPort("14200");
  expect(container.textContent).toContain("token write failed");
  await act(async () => action("启动 Web 访问").click());
  expect(webAccessStart).not.toHaveBeenCalled();
  await act(async () => { field.focus(); field.blur(); });
  await act(async () => action("启动 Web 访问").click());
  expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ webAccessToken: running.token }));
  expect(webAccessStart).toHaveBeenCalledOnce();
  expect(container.textContent).not.toContain("token write failed");
});

it("prevents another credential edit while start awaits a confirmed port", async () => {
  const write = Promise.withResolvers<void>();
  updateAppSettings.mockReturnValueOnce(write.promise);
  webAccessStart.mockResolvedValue(running);
  await render();
  await blurPort("14200");
  await act(async () => action("启动 Web 访问").click());
  const inputs = [...container.querySelectorAll<HTMLInputElement>('input[aria-label]:not([role=switch])')];
  const locked = inputs.map(input => input.readOnly);
  const rotate = [...container.querySelectorAll("button")].find(b => b.textContent?.includes("重新生成"))!;
  const disabled = rotate.disabled;
  await act(async () => write.resolve());
  expect(locked).toEqual([true, true]);
  expect(disabled).toBe(true);
  expect(webAccessStart).toHaveBeenCalledOnce();
  expect(inputs.every(input => !input.readOnly)).toBe(true);
});

it("shows the committed token after cancelling a later draft during a slow write", async () => {
  const write = Promise.withResolvers<void>();
  updateAppSettings.mockReturnValueOnce(write.promise);
  await render();
  const field = container.querySelector<HTMLInputElement>('input[aria-label="访问凭证 (Token)"]')!;
  for (const value of [running.token, ""]) {
    await act(async () => {
      field.focus();
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => field.blur());
  }
  await act(async () => write.resolve());
  expect(updateAppSettings).toHaveBeenCalledOnce();
  expect(field.value).toBe(running.token);
});
