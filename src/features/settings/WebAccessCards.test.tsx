import { queueSettingsEdit } from "./settings-write";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { WebWanPane } from "./WebWanPane";
import { WebAuthCard } from "./WebAuthCard";
import { WebDevicesCard } from "./WebDevicesCard";
import { ProxySection } from "./ProxySection";

const ipc = vi.hoisted(() => ({
  getAppSettings: vi.fn(),
  updateAppSettings: vi.fn(),
  refreshAppSettings: vi.fn(),
  webDevices: vi.fn(),
  webDeviceRename: vi.fn(),
  webDeviceApprove: vi.fn(),
  webDeviceRevoke: vi.fn(),
  webRelayStatus: vi.fn(),
  webRelayStart: vi.fn(),
  relayDeployPack: vi.fn(),
  rotateWebPairKey: vi.fn(),
  relayDeploy: vi.fn(),
}));
const events = vi.hoisted(() => ({
  listenSettingsChanged: vi.fn(),
  listenWebDevices: vi.fn(),
  listenRelay: vi.fn(),
}));
const pickSavePath = vi.hoisted(() => vi.fn());
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/lib/events", () => events);
vi.mock("@/lib/platform", () => ({ isWeb: false, pickSavePath }));

let root: Root;
let container: HTMLDivElement;
const device = { id: "abc123", approvedAt: 1, name: "", userAgent: "Macintosh Chrome/1 Edg/2" };

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.resetAllMocks();
  for (const subscribe of Object.values(events)) subscribe.mockResolvedValue(() => {});
  ipc.getAppSettings.mockResolvedValue({});
  ipc.updateAppSettings.mockResolvedValue(undefined);
  ipc.refreshAppSettings.mockResolvedValue({});
  ipc.webDevices.mockResolvedValue([device]);
  ipc.webRelayStatus.mockResolvedValue(null);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function show(node: ReactNode) {
  await act(async () => root.render(node));
}

function input(label: string) {
  return container.querySelector<HTMLInputElement>('input[aria-label="' + label + '"]')!;
}

async function type(label: string, text: string) {
  await act(async () => {
    const el = input(label);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, text);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function click(text: string) {
  const button = [...container.querySelectorAll("button")].find((el) =>
    el.textContent?.trim() === text || el.getAttribute("aria-label") === text);
  expect(button).toBeTruthy();
  await act(async () => button!.click());
}

it("does not overwrite a proxy draft edited while settings were loading", async () => {
  const pending = Promise.withResolvers<{ systemProxyUrl: string }>();
  ipc.getAppSettings.mockReturnValueOnce(pending.promise);
  await show(<ProxySection />);
  await type("代理地址", "http://draft");
  await act(async () => pending.resolve({ systemProxyUrl: "http://old" }));
  expect(input("代理地址").value).toBe("http://draft");
});

it("does not replace a newer proxy draft after the previous save fails", async () => {
  const pending = Promise.withResolvers<void>();
  ipc.updateAppSettings.mockReturnValueOnce(pending.promise);
  await show(<ProxySection />);
  await type("代理地址", "http://submitted");
  await click("保存代理设置");
  await type("代理地址", "http://second");
  await act(async () => pending.reject(new Error("write refused")));
  expect(input("代理地址").value).toBe("http://second");
  expect(container.textContent).toContain("write refused");
});

it("keeps later relay address and key edits when its initial lookup returns", async () => {
  const pending = Promise.withResolvers<object>();
  ipc.getAppSettings.mockReturnValueOnce(pending.promise);
  await show(<WebWanPane onInfoRefresh={() => {}} />);
  await type("中转地址", "https://new.example");
  await type("中转密钥", "draft");
  await act(async () => pending.resolve({ webRelayUrl: "old", webRelayKey: "old" }));
  expect(input("中转地址").value).toBe("https://new.example");
  expect(input("中转密钥").value).toBe("draft");
});

it("does not write a deployment pack if the picker resolves after leaving WAN", async () => {
  const picker = Promise.withResolvers<string>();
  pickSavePath.mockReturnValueOnce(picker.promise);
  await show(<WebWanPane onInfoRefresh={() => {}} />);
  await click("源码");
  await show(null);
  await act(async () => picker.resolve("fixture.zip"));
  expect(ipc.relayDeployPack).not.toHaveBeenCalled();
});

it("prevents overlapping exports or a competing relay dial during deployment", async () => {
  const deploy = Promise.withResolvers<object>();
  ipc.relayDeploy.mockReturnValueOnce(deploy.promise);
  await show(<WebWanPane onInfoRefresh={() => {}} />);
  await type("中转地址", "https://relay.example");
  await type("中转密钥", "key");
  await type("Cloudflare API Token", "mock");
  await click("一键部署");
  await click("源码");
  await click("连接中转");
  await act(async () => deploy.resolve({ url: "https://new.example", key: "new", accountName: "mock" }));
  expect(pickSavePath).not.toHaveBeenCalled();
  expect(ipc.webRelayStart).not.toHaveBeenCalled();
  expect(ipc.updateAppSettings).toHaveBeenCalledWith(expect.objectContaining({ webRelayKey: "new" }), "relayTarget");
  expect(input("Cloudflare API Token").value).toBe("");
});

it("rejects outdated pairing codes and hides the code after a disable event", async () => {
  const first = Promise.withResolvers<object>();
  ipc.refreshAppSettings.mockReturnValueOnce(first.promise);
  await show(<WebAuthCard />);
  await act(async () => events.listenSettingsChanged.mock.calls[0][0]());
  await act(async () => first.resolve({ webAuthEnabled: true, webAuthKey: "old-code" }));
  expect(container.textContent).not.toContain("old-code");
  expect(container.querySelector<HTMLButtonElement>('button[aria-label="复制密钥"]')!.disabled).toBe(true);
});

it("never submits a pairing change after the page closes during its read", async () => {
  const pending = Promise.withResolvers<object>();
  await show(<WebAuthCard />);
  ipc.getAppSettings.mockReturnValueOnce(pending.promise);
  ipc.refreshAppSettings.mockReturnValueOnce(pending.promise);
  await click("启用授权");
  await show(null);
  await act(async () => pending.resolve({}));
  expect(ipc.updateAppSettings).not.toHaveBeenCalled();
});

it("keeps the device list from the newest event", async () => {
  const first = Promise.withResolvers<object[]>();
  ipc.webDevices.mockReturnValueOnce(first.promise);
  await show(<WebDevicesCard />);
  await act(async () => events.listenWebDevices.mock.calls[0][0]());
  await act(async () => first.resolve([]));
  expect(container.textContent).toContain("Mac · Edge");
});

it("shows rename failures without losing the new name and retries once", async () => {
  ipc.webDeviceRename.mockRejectedValueOnce(new Error("rename failed")).mockResolvedValueOnce(undefined);
  await show(<WebDevicesCard />);
  await click("重命名");
  await type("重命名", "my tablet");
  const enter = () => act(async () => {
    input("重命名").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  await enter();
  expect(container.textContent).toContain("rename failed");
  expect(input("重命名").value).toBe("my tablet");
  ipc.webDevices.mockResolvedValue([{ ...device, name: "my tablet" }]);
  await enter();
  expect(ipc.webDeviceRename).toHaveBeenCalledTimes(2);
  expect(container.textContent).toContain("my tablet");
});

async function deployFromPane() {
  await show(<WebWanPane onInfoRefresh={() => {}} />);
  await type("Cloudflare API Token", "fixture");
  await click("一键部署");
}

it("finishes saving the one-time key for an explicit deployment even after closing", async () => {
  const deployment = Promise.withResolvers<object>();
  ipc.relayDeploy.mockReturnValueOnce(deployment.promise);
  await deployFromPane();
  await show(null);
  await act(async () => deployment.resolve({ url: "https://example.test", key: "fresh" }));
  expect(ipc.updateAppSettings).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ webRelayKey: "fresh" }), "relayTarget",
  );
  expect(ipc.webRelayStart).not.toHaveBeenCalled();
});

it("never overwrites a later deployment after reopening the page", async () => {
  const old = Promise.withResolvers<object>();
  ipc.relayDeploy.mockReturnValueOnce(old.promise)
    .mockResolvedValueOnce({ url: "https://new.test", key: "second" });
  await deployFromPane();
  await show(null);
  await deployFromPane();
  await act(async () => old.resolve({ url: "https://old.test", key: "first" }));
  expect(ipc.updateAppSettings).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ webRelayKey: "second" }), "relayTarget",
  );
});

it("discards an in-flight pairing rotation when the backend disables pairing", async () => {
  const rotation = Promise.withResolvers<string>();
  ipc.refreshAppSettings.mockResolvedValueOnce({ webAuthEnabled: true, webAuthKey: "current" });
  ipc.rotateWebPairKey.mockReturnValueOnce(rotation.promise);
  await show(<WebAuthCard />);
  await act(async () => container.querySelector<HTMLButtonElement>("button[title]")!.click());
  expect(ipc.rotateWebPairKey).toHaveBeenCalledOnce();
  await act(async () => events.listenSettingsChanged.mock.calls[0][0]());
  await act(async () => rotation.resolve("stale"));
  expect(container.textContent).not.toContain("stale");
  expect(container.textContent).toContain("启用授权");
});

it("waits for the current authorization state before offering to replace it", async () => {
  const settings = Promise.withResolvers<object>();
  ipc.refreshAppSettings.mockReturnValueOnce(settings.promise);
  await show(<WebAuthCard />);
  const button = [...container.querySelectorAll("button")].find((b) => b.textContent === "启用授权");
  expect(button?.disabled).toBe(true);
  await act(async () => settings.resolve({ webAuthEnabled: true, webAuthKey: "current" }));
  expect(container.textContent).toContain("current");
});

it("waits for an earlier editor and merges proxy changes into a fresh settings read", async () => {
  const first = Promise.withResolvers<void>();
  ipc.updateAppSettings.mockReturnValueOnce(first.promise);
  await show(<><WebAuthCard /><ProxySection /></>);
  await click("启用授权");
  await type("代理地址", "http://proxy.test");
  await click("保存代理设置");
  const pendingWrites = ipc.updateAppSettings.mock.calls.length;
  ipc.refreshAppSettings.mockResolvedValue({ webAuthEnabled: true, webAuthKey: "fresh" });
  await act(async () => first.resolve());
  expect(pendingWrites).toBe(1);
  expect(ipc.updateAppSettings).toHaveBeenNthCalledWith(1, expect.objectContaining({ webAuthEnabled: true }), "pairing");
  expect(ipc.updateAppSettings).toHaveBeenCalledTimes(2);
  expect(ipc.updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({
    webAuthEnabled: true,
    webAuthKey: "fresh",
    systemProxyUrl: "http://proxy.test",
  }));
});

it("finishes an accepted proxy save after leaving during its settings read", async () => {
  const read = Promise.withResolvers<object>();
  await show(<ProxySection />);
  await type("代理地址", "http://proxy.test");
  ipc.refreshAppSettings.mockReturnValueOnce(read.promise);
  await click("保存代理设置");
  await show(null);
  await act(async () => read.resolve({ webAuthKey: "fresh" }));
  expect(ipc.updateAppSettings).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ systemProxyUrl: "http://proxy.test", webAuthKey: "fresh" }),
  );
});

async function openNewRelay() {
  await show(<WebWanPane onInfoRefresh={() => {}} />);
  await type("中转地址", "https://new.test");
  await type("中转密钥", "second");
}

it("retains the new native relay target after leaving WAN before an older deployment completes", async () => {
  const deploy = Promise.withResolvers<object>();
  const dial = Promise.withResolvers<object>();
  ipc.relayDeploy.mockReturnValueOnce(deploy.promise);
  ipc.webRelayStart.mockReturnValueOnce(dial.promise);
  await deployFromPane();
  await show(null);
  await openNewRelay();
  await click("连接中转");
  expect(ipc.webRelayStart).toHaveBeenCalledExactlyOnceWith("https://new.test", "second");
  await show(null);
  await act(async () => dial.resolve({ connected: true }));
  await act(async () => deploy.resolve({ url: "https://old.test", key: "first" }));
  expect(ipc.updateAppSettings).not.toHaveBeenCalled();
});

it("queues native relay persistence behind an older deployment save already in flight", async () => {
  const deploy = Promise.withResolvers<object>();
  const read = Promise.withResolvers<object>();
  ipc.relayDeploy.mockReturnValueOnce(deploy.promise);
  await deployFromPane();
  await show(null);
  await openNewRelay();
  ipc.refreshAppSettings.mockReturnValueOnce(read.promise);
  await act(async () => deploy.resolve({ url: "https://old.test", key: "first" }));
  await click("连接中转");
  const startsBeforeWrite = ipc.webRelayStart.mock.calls.length;
  await act(async () => read.resolve({}));
  expect(startsBeforeWrite).toBe(0);
  expect(ipc.updateAppSettings).toHaveBeenCalledWith(expect.objectContaining({ webRelayKey: "first" }), "relayTarget");
  expect(ipc.webRelayStart).toHaveBeenCalledExactlyOnceWith("https://new.test", "second");
  expect(ipc.updateAppSettings.mock.invocationCallOrder[0]).toBeLessThan(
    ipc.webRelayStart.mock.invocationCallOrder[0],
  );
});

it("revokes on the first click even with an active device-name draft", async () => {
  const rename = Promise.withResolvers<boolean>();
  ipc.webDeviceRename.mockReturnValueOnce(rename.promise);
  ipc.webDeviceRevoke.mockResolvedValueOnce(true);
  await show(<WebDevicesCard />);
  await click("重命名");
  await type("重命名", "unsaved");
  const remove = [...container.querySelectorAll("button")].find((b) => b.textContent === "删除")!;
  await act(async () => input("重命名").focus());
  await act(async () => remove.focus());
  await act(async () => remove.click());
  await act(async () => rename.resolve(true));
  expect(ipc.webDeviceRevoke).toHaveBeenCalledExactlyOnceWith(device.id);
  expect(ipc.webDeviceRename).not.toHaveBeenCalled();
});

it("finishes an explicit pairing code rotation after leaving while queued", async () => {
  const previous = Promise.withResolvers<void>();
  ipc.refreshAppSettings.mockResolvedValue({ webAuthEnabled: true, webAuthKey: "current" });
  await show(<WebAuthCard />);
  const blocking = queueSettingsEdit(() => previous.promise);
  await act(async () => container.querySelector<HTMLButtonElement>("button[title]")!.click());
  await show(null);
  await act(async () => {
    previous.resolve();
    await blocking;
  });
  expect(ipc.rotateWebPairKey).toHaveBeenCalledOnce();
  expect(ipc.refreshAppSettings).toHaveBeenCalledOnce();
});
