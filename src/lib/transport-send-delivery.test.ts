import { afterEach, beforeEach, expect, it, vi } from "vitest";

class Socket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static current: Socket;
  readyState = Socket.CONNECTING;
  onopen?: () => void;
  onmessage?: (event: { data: string }) => void;
  onclose?: () => void;
  send = vi.fn<(frame: string) => void>();

  constructor() { Socket.current = this; }
  open() {
    this.readyState = Socket.OPEN;
    this.onopen?.();
  }
  receive(frame: object) { this.onmessage?.({ data: JSON.stringify(frame) }); }
  close() {
    this.readyState = 3;
    this.onclose?.();
  }
}

let bridge: typeof import("./transport");

beforeEach(async () => {
  vi.resetModules();
  vi.stubGlobal("WebSocket", Socket);
  bridge = await import("./transport");
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("tags only a handed-off send without a receipt, preserves response IDs and never replays on reconnect", async () => {
  const events = vi.fn();
  const off = await bridge.listen("engine://event", events);
  const socket = Socket.current;
  socket.open();
  const abort = new AbortController();
  const results = Promise.allSettled([
    bridge.invoke("send_message", { runId: "pending" }),
    bridge.invoke("load_session_page", { sessionId: "s" }),
    bridge.invoke("send_message", { runId: "refused" }),
    bridge.invoke("send_message", { runId: "accepted" }),
    bridge.invoke("send_message", { runId: "cancelled" }, abort.signal),
    bridge.invoke("live_runs", { runIds: ["pending"] }),
  ]);
  await vi.advanceTimersByTimeAsync(0);
  const frames = socket.send.mock.calls.map(([text]) => JSON.parse(text));
  const id = (runId: string) => frames.find(frame => frame.args.runId === runId).id;
  expect(frames).toHaveLength(6);
  expect(id("pending")).toEqual(expect.any(Number));
  abort.abort();
  socket.receive({ type: "event", name: "engine://event", payload: { runId: "pending" } });
  socket.receive({ type: "response", id: id("accepted"), ok: true, payload: { runId: "accepted" } });
  socket.receive({ type: "response", id: id("refused"), ok: false, error: "explicit refusal" });
  socket.close();
  const [unanswered, read, refused, accepted, cancelled, live] = await results;
  expect(unanswered).toMatchObject({ status: "rejected", reason: { code: "CCGUI_SEND_DELIVERY_UNKNOWN" } });
  expect(unanswered.status === "rejected" && unanswered.reason).toBeInstanceOf(bridge.SendDeliveryUnknownError);
  for (const result of [read, refused, cancelled, live]) {
    expect(result.status).toBe("rejected");
    if (result.status === "rejected") expect(result.reason).not.toBeInstanceOf(bridge.SendDeliveryUnknownError);
  }
  expect(refused).toMatchObject({ reason: { message: "explicit refusal" } });
  expect(accepted).toEqual({ status: "fulfilled", value: { runId: "accepted" } });
  expect(cancelled).toMatchObject({ reason: { name: "AbortError" } });
  expect(events).toHaveBeenCalledOnce();
  const reconnected = vi.fn();
  const unsubscribe = bridge.onWebReconnect(reconnected);
  await vi.advanceTimersByTimeAsync(1000);
  expect(Socket.current).not.toBe(socket);
  Socket.current.open();
  expect(reconnected).toHaveBeenCalledOnce();
  unsubscribe();
  off();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(Socket.current.send).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps disconnect before open and synchronous send failure definite", async () => {
  const { invoke } = bridge;
  const pending = invoke("send_message", { runId: "before-open" });
  Socket.current.close();
  await expect(pending).rejects.toBeInstanceOf(Error);
  await expect(pending).rejects.not.toHaveProperty("code");
  expect(Socket.current.send).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1000);
  Socket.current.open();
  Socket.current.send.mockImplementationOnce(() => { throw new Error("write refused"); });
  await expect(invoke("send_message")).rejects.toThrow("write refused");
  expect(vi.getTimerCount()).toBe(0);
});
