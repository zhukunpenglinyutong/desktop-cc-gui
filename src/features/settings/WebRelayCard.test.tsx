import { vi } from "vitest";

const webRelayStatus = vi.fn();
const webRelayStart = vi.fn();
const webRelayStop = vi.fn();
const webRelayUnattended = vi.fn();
const refreshAppSettings = vi.fn();

vi.mock("@/lib/ipc", () => ({
  ipc: {
    webRelayStatus: () => webRelayStatus(),
    webRelayStart: (url: string, key: string) => webRelayStart(url, key),
    webRelayStop: () => webRelayStop(),
    webRelayUnattended: (enabled: boolean) => webRelayUnattended(enabled),
    refreshAppSettings: () => refreshAppSettings(),
  },
}));

vi.mock("@/lib/events", () => ({
  listenRelay: () => Promise.resolve(() => {}),
  listenSettingsChanged: () => Promise.resolve(() => {}),
}));

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import "@/lib/i18n";
import { useAccessTask } from "./useWebAccessTask";
import { WebRelayCard } from "./WebRelayCard";
import { queueSettingsEdit } from "./settings-write";

declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const noop = () => {};
const CONNECTED = {
  url: "https://relay.example/",
  agentUrl: "wss://relay.example/agent?key=KEY",
  connected: true,
  error: null,
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  webRelayStatus.mockReset().mockResolvedValue(null);
  webRelayStart.mockReset().mockResolvedValue(CONNECTED);
  webRelayStop.mockReset().mockResolvedValue(undefined);
  webRelayUnattended.mockReset().mockResolvedValue(undefined);
  refreshAppSettings
    .mockReset()
    .mockResolvedValue({ webRelayUnattended: false });

  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function RelayFixture({ onInfoRefresh, empty }: { onInfoRefresh: () => void; empty: boolean }) {
  const relayTasks = useAccessTask();
  return (
    <WebRelayCard
      relayTasks={relayTasks}
      relayUrl={empty ? "" : "https://relay.example"}
      relayKey={empty ? "" : "KEY"}
      onRelayUrlChange={noop}
      onRelayKeyChange={noop}
      onInfoRefresh={onInfoRefresh}
    />
  );
}

async function render(onInfoRefresh: () => void = noop, empty = false) {
  await act(async () => {
    root.render(<RelayFixture onInfoRefresh={onInfoRefresh} empty={empty} />);
  });
}

describe("WebRelayCard 无人值守", () => {
  it("writes the marker and dials right away when switched on", async () => {
    await render();
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.checked,
    ).toBe(false);

    await act(async () => {
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')?.click();
    });

    expect(webRelayUnattended).toHaveBeenCalledWith(true);
    // The point of the switch is a tunnel that is up, not one that waits for
    // the next launch.
    expect(webRelayStart).toHaveBeenCalledWith("https://relay.example", "KEY");
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.checked,
    ).toBe(true);
  });

  it("switching it off only drops the marker, it does not disconnect", async () => {
    refreshAppSettings.mockResolvedValue({ webRelayUnattended: true });
    webRelayStatus.mockResolvedValue(CONNECTED);
    await render();
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.checked,
    ).toBe(true);

    await act(async () => {
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')?.click();
    });

    expect(webRelayUnattended).toHaveBeenCalledWith(false);
    expect(webRelayStop).not.toHaveBeenCalled();
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.checked,
    ).toBe(false);
  });

  it("断开中转 clears the marker too — one action means 'do not come back'", async () => {
    refreshAppSettings.mockResolvedValue({ webRelayUnattended: true });
    webRelayStatus.mockResolvedValue(CONNECTED);
    await render();
    const button = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.trim(),
    );
    expect(button?.textContent).toBe("断开中转");

    refreshAppSettings.mockResolvedValue({ webRelayUnattended: false });
    await act(async () => {
      button?.click();
    });

    expect(webRelayStop).toHaveBeenCalled();
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.checked,
    ).toBe(false);
  });

  it("cannot be switched on without an address to dial", async () => {
    await render(noop, true);
    expect(
      container.querySelector<HTMLInputElement>('input[type="checkbox"]')
        ?.disabled,
    ).toBe(true);
  });
});

it("does not dial after leaving while the unattended setting is pending", async () => {
  const marker = Promise.withResolvers<void>();
  webRelayUnattended.mockReturnValueOnce(marker.promise);
  await render();
  await act(async () => container.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
  await act(async () => root.render(null));
  await act(async () => marker.resolve());
  expect(webRelayStart).not.toHaveBeenCalled();
});

it("blocks concurrent marker changes and relay commands during a toggle", async () => {
  const marker = Promise.withResolvers<void>();
  webRelayUnattended.mockReturnValueOnce(marker.promise);
  await render();
  const toggle = container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  await act(async () => toggle.click());
  expect(toggle.disabled).toBe(true);
  expect([...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "连接中转")?.disabled).toBe(true);
  await act(async () => marker.resolve());
  expect(webRelayStart).toHaveBeenCalledTimes(1);
});

it("ignores the initial status when it returns after the post-dial refresh", async () => {
  const previous = Promise.withResolvers<null>();
  webRelayStatus.mockReturnValueOnce(previous.promise).mockResolvedValue(CONNECTED);
  await render();
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "连接中转")!.click());
  await act(async () => previous.resolve(null));
  expect(container.textContent).toContain("断开中转");
});

it("shows failure to disconnect even when the last snapshot was connected", async () => {
  webRelayStatus.mockResolvedValue(CONNECTED);
  webRelayStop.mockRejectedValue(new Error("stop failed"));
  await render();
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "断开中转")!.click());
  expect(container.querySelector('button[aria-label*="stop failed"]')).toBeTruthy();
});

it("honors an accepted disconnect after navigating away during another settings edit", async () => {
  webRelayStatus.mockResolvedValue(CONNECTED);
  await render();
  const first = Promise.withResolvers<void>();
  const blocking = queueSettingsEdit(() => first.promise);
  const stop = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "断开中转");
  await act(async () => stop!.click());
  await act(async () => root.render(null));
  expect(webRelayStop).not.toHaveBeenCalled();
  await act(async () => {
    first.resolve();
    await blocking;
  });
  expect(webRelayStop).toHaveBeenCalledOnce();
});

it.each([true, false])("finishes the accepted unattended change to %s after leaving without dialing", async (enabled) => {
  refreshAppSettings.mockResolvedValue({ webRelayUnattended: !enabled });
  await render();
  const first = Promise.withResolvers<void>();
  const blocking = queueSettingsEdit(() => first.promise);
  await act(async () => container.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
  await act(async () => root.render(null));
  expect(webRelayUnattended).not.toHaveBeenCalled();
  await act(async () => {
    first.resolve();
    await blocking;
  });
  expect(webRelayUnattended).toHaveBeenCalledExactlyOnceWith(enabled);
  expect(webRelayStart).not.toHaveBeenCalled();
});

it("refreshes the LAN parent when a running dial finishes after leaving WAN", async () => {
  const refresh = vi.fn();
  const dial = Promise.withResolvers<typeof CONNECTED>();
  webRelayStart.mockReturnValueOnce(dial.promise);
  await render(refresh);
  const start = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "连接中转");
  await act(async () => start!.click());
  expect(webRelayStart).toHaveBeenCalledOnce();
  await act(async () => root.render(null));
  await act(async () => dial.resolve(CONNECTED));
  expect(refresh).toHaveBeenCalledOnce();
  expect(webRelayStatus).toHaveBeenCalledOnce();
});
