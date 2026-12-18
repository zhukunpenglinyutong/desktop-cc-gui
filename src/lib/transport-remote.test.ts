import { gzipSync } from "node:zlib";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

class FakeWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly instances: FakeWebSocket[] = [];

  readyState = FakeWebSocket.CONNECTING;
  onopen?: () => void;
  onmessage?: (event: { data: string | ArrayBuffer }) => void;
  send = vi.fn<(message: string) => void>();

  constructor(readonly url: string) {
    FakeWebSocket.instances.push(this);
  }

  open() {
    this.readyState = FakeWebSocket.OPEN;
    this.onopen?.();
  }

  receive(data: string | ArrayBuffer) {
    this.onmessage?.({ data });
  }
}

const eventName = "engine://event";
const gzipNegotiation = { protocol: 2, encoding: "gzip" };
const receiveOptions = { timeout: 2000 };

function gzipFrame(message: object): ArrayBuffer {
  return Uint8Array.from(gzipSync(JSON.stringify(message))).buffer;
}

beforeEach(() => {
  vi.resetModules();
  FakeWebSocket.instances.length = 0;
  vi.stubGlobal("WebSocket", FakeWebSocket);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

async function openBridge(negotiation: Partial<typeof gzipNegotiation> = {}) {
  const { invoke, listen } = await import("./transport");
  const onEvent = vi.fn();
  await listen(eventName, onEvent);
  const socket = FakeWebSocket.instances[0];
  socket.open();
  socket.receive(JSON.stringify({ type: "hello", version: "1.2.9", ...negotiation }));
  return { invoke, onEvent, socket };
}

async function expectHistoryResponse(
  { invoke, socket }: Awaited<ReturnType<typeof openBridge>>,
  encode: (frame: object) => string | ArrayBuffer,
): Promise<void> {
  const history = {
    messages: [{ id: "message-1", role: "user", content: "历史消息 🙂" }],
    nextBefore: null,
    subagentHistory: [],
  };
  const onResponse = vi.fn();
  void invoke("load_session_page", { engine: "claude", sessionId: "example", limit: 1 }).then(
    (payload) => onResponse({ payload }),
    (error: unknown) => onResponse({ error }),
  );
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledOnce());
  const { id } = JSON.parse(socket.send.mock.calls[0][0]) as { id: number };
  socket.receive(encode({ type: "response", id, ok: true, payload: history }));
  await vi.waitFor(() => expect(onResponse).toHaveBeenCalledWith({ payload: history }), receiveOptions);
}

it("offers protocol 2 and gzip when DecompressionStream is available", async () => {
  expect(typeof DecompressionStream).toBe("function");
  const { socket } = await openBridge();
  expect(Object.fromEntries(new URL(socket.url).searchParams)).toMatchObject({
    protocol: "2",
    encoding: "gzip",
  });
});

it("decodes a gzip binary history response after a gzip hello", async () => {
  await expectHistoryResponse(await openBridge(gzipNegotiation), gzipFrame);
});

it("delivers a gzip event before the text event that follows it", async () => {
  const { onEvent, socket } = await openBridge(gzipNegotiation);
  socket.receive(gzipFrame({ type: "event", name: eventName, payload: "first" }));
  socket.receive(JSON.stringify({ type: "event", name: eventName, payload: "second" }));
  await vi.waitFor(() => {
    expect(onEvent.mock.calls).toEqual([[{ payload: "first" }], [{ payload: "second" }]]);
  }, receiveOptions);
});

it("reads legacy plain-text history without DecompressionStream", async () => {
  vi.stubGlobal("DecompressionStream", undefined);
  const bridge = await openBridge();
  expect(new URL(bridge.socket.url).searchParams.has("encoding")).toBe(false);
  await expectHistoryResponse(bridge, JSON.stringify);
});
