import { gzipSync } from "node:zlib";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

class FakeWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;
  static readonly instances: FakeWebSocket[] = [];

  readyState = FakeWebSocket.CONNECTING;
  onopen?: () => void;
  onmessage?: (event: { data: string | ArrayBuffer }) => void;
  onclose?: () => void;
  send = vi.fn<(message: string) => void>();
  close = vi.fn(() => {
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.();
  });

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
  vi.useRealTimers();
  vi.doUnmock("./remote-wire");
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

it("drains frames already received before disconnect and rejects only unanswered requests", async () => {
  vi.useFakeTimers();
  let markDecodeStarted!: () => void;
  let releaseDecode!: () => void;
  const decodeStarted = new Promise<void>((resolve) => {
    markDecodeStarted = resolve;
  });
  const decodedHistory = {
    messages: [{ id: "message-1", role: "user", content: "历史消息 🙂" }],
    nextBefore: null,
    subagentHistory: [],
  };
  const decodedResponse = JSON.stringify({
    type: "response",
    id: 1,
    ok: true,
    payload: decodedHistory,
  });
  const decoded = new Promise<string>((resolve) => {
    releaseDecode = () => resolve(decodedResponse);
  });
  const decodeRemoteFrame = vi.fn(() => {
    markDecodeStarted();
    return decoded;
  });
  vi.doMock("./remote-wire", () => ({
    REMOTE_PROTOCOL: 2,
    decodeRemoteFrame,
  }));

  const { invoke, listen } = await import("./transport");
  const timeline: string[] = [];
  const onEvent = vi.fn((event: unknown) => {
    timeline.push(`event:${(event as { payload: string }).payload}`);
  });
  await listen(eventName, onEvent);
  const oldSocket = FakeWebSocket.instances[0];
  oldSocket.open();
  oldSocket.receive(JSON.stringify({ type: "hello", version: "1.2.9", ...gzipNegotiation }));

  const firstResult = vi.fn();
  const secondResult = vi.fn();
  void invoke("load_session_page", { engine: "claude", sessionId: "example", limit: 1 }).then(
    (payload) => {
      timeline.push("response");
      firstResult({ payload });
    },
    (error: unknown) => firstResult({ error }),
  );
  void invoke("list_sessions", {}).then(
    (payload) => secondResult({ payload }),
    (error: unknown) => secondResult({ error }),
  );
  await vi.waitFor(() => expect(oldSocket.send).toHaveBeenCalledTimes(2));

  oldSocket.receive(gzipFrame({ type: "response", id: 1, ok: true, payload: decodedHistory }));
  await decodeStarted;
  oldSocket.receive(JSON.stringify({ type: "event", name: eventName, payload: "before-close" }));
  oldSocket.close();
  expect(oldSocket.close).toHaveBeenCalledOnce();
  for (let index = 0; index < 10; index += 1) await Promise.resolve();
  expect(firstResult).not.toHaveBeenCalled();
  releaseDecode();

  await vi.waitFor(() => expect(firstResult).toHaveBeenCalledWith({ payload: decodedHistory }));
  await vi.waitFor(() => expect(onEvent).toHaveBeenCalledWith({ payload: "before-close" }));
  expect(timeline).toEqual(["response", "event:before-close"]);
  expect(secondResult).toHaveBeenCalledWith({ error: expect.any(Error) });
  expect(secondResult.mock.calls[0][0].error.message).toBe("web bridge disconnected");

  vi.advanceTimersByTime(1000);
  await Promise.resolve();
  const newSocket = FakeWebSocket.instances[1];
  expect(newSocket).toBeDefined();
  newSocket.open();
  newSocket.receive(JSON.stringify({ type: "hello", version: "1.2.9", ...gzipNegotiation }));
  oldSocket.receive(JSON.stringify({ type: "event", name: eventName, payload: "late-old" }));
  newSocket.receive(JSON.stringify({ type: "event", name: eventName, payload: "new-connection" }));
  await vi.waitFor(() => expect(onEvent).toHaveBeenCalledWith({ payload: "new-connection" }));
  expect(onEvent.mock.calls.map(([event]) => (event as { payload: string }).payload)).toEqual([
    "before-close",
    "new-connection",
  ]);
});

it("records a listener error without preventing later listeners from receiving the event", async () => {
  const { listen } = await import("./transport");
  const listenerError = new Error("listener failed");
  const firstListener = vi.fn(() => {
    throw listenerError;
  });
  const laterListener = vi.fn();
  const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
  await listen(eventName, firstListener);
  await listen(eventName, laterListener);
  const socket = FakeWebSocket.instances[0];
  socket.open();
  socket.receive(JSON.stringify({ type: "hello", version: "1.2.9" }));
  socket.receive(JSON.stringify({ type: "event", name: eventName, payload: "survives-listener-error" }));

  await vi.waitFor(() => expect(laterListener).toHaveBeenCalledWith({ payload: "survives-listener-error" }));
  expect(errorSpy.mock.calls.some((args) => args.includes(listenerError))).toBe(true);
  errorSpy.mockRestore();
});

it("waits for the previous socket to drain before issuing concurrent requests on one new connection", async () => {
  vi.useFakeTimers();
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<string>();
  vi.doMock("./remote-wire", () => ({
    REMOTE_PROTOCOL: 2,
    decodeRemoteFrame: () => {
      started.resolve();
      return release.promise;
    },
  }));
  const { invoke, socket, onEvent } = await openBridge(gzipNegotiation);
  const original = invoke("load_session_page");
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledOnce());
  const { id } = JSON.parse(socket.send.mock.calls[0][0]);
  socket.receive(gzipFrame({ type: "response", id, ok: true }));
  await started.promise;
  socket.receive(JSON.stringify({ type: "event", name: eventName, payload: "from-first" }));
  socket.close();
  const later = [invoke("list_sessions"), invoke("list_engines")];
  await vi.advanceTimersByTimeAsync(1100);
  expect(FakeWebSocket.instances).toHaveLength(1);
  release.resolve(JSON.stringify({ type: "response", id, ok: true, payload: "old history" }));
  await expect(original).resolves.toBe("old history");
  await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(2));
  expect(onEvent.mock.calls).toEqual([[{ payload: "from-first" }]]);
  const next = FakeWebSocket.instances[1];
  next.open();
  next.receive(JSON.stringify({ type: "hello", version: "next" }));
  await vi.waitFor(() => expect(next.send).toHaveBeenCalledTimes(2));
  const requests = next.send.mock.calls.map(([raw]) => JSON.parse(raw) as { cmd: string; id: number });
  for (const req of requests.toReversed()) {
    next.receive(JSON.stringify({ type: "response", id: req.id, ok: true, payload: req.cmd }));
  }
  expect(await Promise.all(later)).toEqual(["list_sessions", "list_engines"]);
  await vi.advanceTimersByTimeAsync(2000);
  expect(FakeWebSocket.instances).toHaveLength(2);
});

it("releases concurrent callers when the first connection closes before opening and accepts a fresh request", async () => {
  vi.useFakeTimers();
  const { invoke, serverVersion } = await import("./transport");
  const callers = Promise.allSettled([invoke("list_sessions"), invoke("list_engines")]);
  const version = serverVersion();
  const first = FakeWebSocket.instances[0];
  first.close();
  const recovery = invoke("list_workspaces");
  expect(await version).toBeNull();
  for (const caller of await callers) {
    expect(caller).toMatchObject({ status: "rejected", reason: new Error("web bridge disconnected") });
  }
  await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(2));
  const next = FakeWebSocket.instances[1];
  next.open();
  next.receive(JSON.stringify({ type: "hello", version: "recovered" }));
  await vi.waitFor(() => expect(next.send).toHaveBeenCalledOnce());
  const { id, cmd } = JSON.parse(next.send.mock.calls[0][0]);
  expect(cmd).toBe("list_workspaces");
  next.receive(JSON.stringify({ type: "response", id, ok: true, payload: ["workspace"] }));
  expect(await recovery).toEqual(["workspace"]);
  expect(await serverVersion()).toBe("recovered");
});

it("negotiates text on reconnect after browser decompression fails and preserves text frames already received", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("DecompressionStream", class {
    constructor() { throw new TypeError("This browser does not support gzip"); }
  });
  const { invoke, socket, onEvent } = await openBridge(gzipNegotiation);
  const calls = Promise.allSettled([invoke("load_session_page"), invoke("list_engines")]);
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledTimes(2));
  const [first, second] = socket.send.mock.calls.map(([raw]) => JSON.parse(raw));
  socket.receive(gzipFrame({ type: "response", id: first.id, ok: true, payload: "history" }));
  socket.receive(JSON.stringify({ type: "response", id: second.id, ok: true, payload: ["codex"] }));
  socket.receive(JSON.stringify({ type: "event", name: eventName, payload: "last" }));
  expect(await calls).toEqual([
    { status: "rejected", reason: new Error("web bridge disconnected") },
    { status: "fulfilled", value: ["codex"] },
  ]);
  expect(onEvent.mock.calls).toEqual([[{ payload: "last" }]]);
  const recovery = invoke("load_session_page");
  await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(2));
  const next = FakeWebSocket.instances[1];
  expect(new URL(next.url).searchParams.has("encoding")).toBe(false);
  next.open();
  next.receive(JSON.stringify({ type: "hello", version: "legacy" }));
  await vi.waitFor(() => expect(next.send).toHaveBeenCalledOnce());
  const { id } = JSON.parse(next.send.mock.calls[0][0]);
  next.receive(JSON.stringify({ type: "response", id, ok: true, payload: "未压缩的历史" }));
  expect(await recovery).toBe("未压缩的历史");
});

it("accepts relay UTF-8 text bytes after a normal request error on the same connection", async () => {
  const { invoke, socket, onEvent } = await openBridge(gzipNegotiation);
  const result = Promise.allSettled([invoke("load_session_page"), invoke("list_sessions")]);
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledTimes(2));
  const [first, second] = socket.send.mock.calls.map(([raw]) => JSON.parse(raw));
  socket.receive(JSON.stringify({ type: "response", id: first.id, ok: false, error: "session missing" }));
  socket.receive(new TextEncoder().encode(JSON.stringify({
    type: "response", id: second.id, ok: true, payload: ["历史 🌱"],
  })).buffer);
  socket.receive(new TextEncoder().encode(JSON.stringify({ type: "event", name: eventName, payload: "已更新" })).buffer);
  expect(await result).toEqual([
    { status: "rejected", reason: new Error("session missing") },
    { status: "fulfilled", value: ["历史 🌱"] },
  ]);
  await vi.waitFor(() => expect(onEvent).toHaveBeenCalledWith({ payload: "已更新" }));
  expect(socket.close).not.toHaveBeenCalled();
  expect(FakeWebSocket.instances).toHaveLength(1);
});
