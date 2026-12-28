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

const history = {
  messages: [{ id: "message-1", role: "user", content: "历史消息 🙂" }],
  nextBefore: null,
  subagentHistory: [],
  latestUsage: { input_tokens: 12 },
};

beforeEach(() => {
  vi.resetModules();
  FakeWebSocket.instances.length = 0;
  vi.stubGlobal("WebSocket", FakeWebSocket);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function openIpc() {
  const { ipc } = await import("./ipc");
  const firstRequest = ipc.loadSessionPage("claude", "example", 100);
  await vi.waitFor(() => expect(FakeWebSocket.instances).toHaveLength(1));
  const socket = FakeWebSocket.instances[0];
  socket.open();
  socket.receive(JSON.stringify({ type: "hello", version: "1.2.9" }));
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledOnce());
  return { ipc, socket, firstRequest };
}

function requestAt(socket: FakeWebSocket, index: number) {
  return JSON.parse(socket.send.mock.calls[index][0]) as {
    id: number;
    cmd: string;
    args: Record<string, unknown>;
  };
}

async function resolveRequest(
  socket: FakeWebSocket,
  index: number,
  payload: unknown,
) {
  const request = requestAt(socket, index);
  socket.receive(JSON.stringify({ type: "response", id: request.id, ok: true, payload }));
  return request;
}

it("carries the latest-page revision and restores the cached page on confirmation", async () => {
  const { ipc, socket, firstRequest } = await openIpc();
  const first = await resolveRequest(socket, 0, { ...history, historyRevision: "revision-a" });
  await expect(firstRequest).resolves.toEqual({ ...history, historyRevision: "revision-a" });
  expect(first.args).toMatchObject({
    engine: "claude",
    sessionId: "example",
    limit: 100,
    historyRevision: "",
  });

  const secondRequestPromise = ipc.loadSessionPage("claude", "example", 100);
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledTimes(2));
  const second = requestAt(socket, 1);
  expect(second.args).toMatchObject({
    engine: "claude",
    sessionId: "example",
    limit: 100,
    historyRevision: "revision-a",
  });
  await resolveRequest(socket, 1, {
    messages: [],
    nextBefore: null,
    historyRevision: "revision-a",
    historyUnchanged: true,
  });
  await expect(secondRequestPromise).resolves.toEqual({ ...history, historyRevision: "revision-a" });
});

it("keeps requesting complete pages when the server does not return a revision", async () => {
  const { ipc, socket, firstRequest } = await openIpc();
  await resolveRequest(socket, 0, history);
  await expect(firstRequest).resolves.toEqual(history);

  const secondRequestPromise = ipc.loadSessionPage("claude", "example", 100);
  await vi.waitFor(() => expect(socket.send).toHaveBeenCalledTimes(2));
  const second = requestAt(socket, 1);
  expect(second.args.historyRevision).toBe("");
  await resolveRequest(socket, 1, history);
  await expect(secondRequestPromise).resolves.toEqual(history);
});
