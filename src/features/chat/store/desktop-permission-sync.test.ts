import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useChatStore } from "../store";
import { startDesktopPermissionSync } from "./desktop-permission-sync";

const host = vi.hoisted(() => ({ isWeb: false, label: "main", invoke: vi.fn() }));
vi.mock("@/lib/transport", () => ({
  get isWeb() { return host.isWeb; },
  invoke: host.invoke,
  listen: vi.fn(async () => () => {}),
}));
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ label: host.label }) }));

let stop: ReturnType<typeof startDesktopPermissionSync>;
beforeEach(() => {
  vi.useFakeTimers();
  host.isWeb = false;
  host.label = "main";
  host.invoke.mockReset().mockResolvedValue(undefined);
  useChatStore.setState({ permission: "manual" });
});
afterEach(() => {
  stop?.();
  vi.useRealTimers();
});

it("publishes the initial desktop mode and coalesces switches while IPC is pending", async () => {
  const pending = Promise.withResolvers<void>();
  host.invoke.mockReturnValueOnce(pending.promise);
  stop = startDesktopPermissionSync();
  expect(host.invoke).toHaveBeenCalledWith("publish_composer_permission", { permission: "manual" });
  useChatStore.setState({ permission: "bypass" });
  useChatStore.setState({ permission: "auto" });
  expect(host.invoke).toHaveBeenCalledOnce();
  pending.resolve();
  await vi.advanceTimersByTimeAsync(0);
  expect(host.invoke).toHaveBeenCalledTimes(2);
  expect(host.invoke).toHaveBeenLastCalledWith("publish_composer_permission", { permission: "auto" });
});

it("retries a failed publication and stops all work on disposal", async () => {
  host.invoke.mockRejectedValue(new Error("IPC unavailable"));
  stop = startDesktopPermissionSync();
  await vi.advanceTimersByTimeAsync(2000);
  expect(host.invoke).toHaveBeenCalledTimes(2);
  stop?.();
  useChatStore.setState({ permission: "plan" });
  await vi.advanceTimersByTimeAsync(4000);
  expect(host.invoke).toHaveBeenCalledTimes(2);
});

it.each(["web", "overlay"])("ignores the %s client's local preference", (client) => {
  host.isWeb = client === "web";
  host.label = host.isWeb ? "main" : "overlay";
  stop = startDesktopPermissionSync();
  useChatStore.setState({ permission: "bypass" });
  expect(host.invoke).not.toHaveBeenCalled();
});
