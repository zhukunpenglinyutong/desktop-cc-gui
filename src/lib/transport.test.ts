import { afterEach, describe, expect, it, vi } from "vitest";
import { WEB_BRIDGE_RECONNECTED_EVENT } from "./settings-events";

class FakeWebSocket {
  static OPEN = 1;
  static instances: FakeWebSocket[] = [];
  readyState = FakeWebSocket.OPEN;
  onopen: (() => void) | null = null;
  onmessage: ((event: unknown) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  send = vi.fn();

  constructor(public url: string) {
    FakeWebSocket.instances.push(this);
  }
}

describe("web bridge reconnect", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    FakeWebSocket.instances.length = 0;
    vi.resetModules();
  });

  it("signals settings listeners when the socket opens", async () => {
    vi.stubGlobal("WebSocket", FakeWebSocket);
    const { invoke } = await import("./transport");
    const reconnected = vi.fn();
    window.addEventListener(WEB_BRIDGE_RECONNECTED_EVENT, reconnected);
    try {
      const request = invoke("get_app_settings");
      expect(FakeWebSocket.instances).toHaveLength(1);
      FakeWebSocket.instances[0].onopen?.();
      expect(reconnected).toHaveBeenCalledOnce();
      await vi.waitFor(() => expect(FakeWebSocket.instances[0].send).toHaveBeenCalledOnce());
      const frame = JSON.parse(FakeWebSocket.instances[0].send.mock.calls[0][0] as string) as { id: number };
      FakeWebSocket.instances[0].onmessage?.({
        data: JSON.stringify({ type: "response", id: frame.id, ok: true, payload: null }),
      });
      await request;
    } finally {
      window.removeEventListener(WEB_BRIDGE_RECONNECTED_EVENT, reconnected);
    }
  });
});
