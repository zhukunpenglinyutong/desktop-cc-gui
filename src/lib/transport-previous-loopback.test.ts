// @vitest-environment node
import { once } from "node:events";
import { createRequire } from "node:module";
import { setImmediate as nextTask, setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";
import { constants, gzipSync } from "node:zlib";
import { afterEach, expect, it, vi } from "vitest";
import type { SessionPage } from "@/lib/ipc";

const requireFromTest = createRequire(import.meta.url);
const wsPackage = requireFromTest.resolve("ws", { paths: [requireFromTest.resolve("jsdom")] });
const { WebSocketServer } = requireFromTest(wsPackage);
const NativeSocket = WebSocket;
const NativeGunzip = DecompressionStream;
const tailName = "audit://tail";
const topics = ["分页读取", "时间排序", "历史搜索", "消息引用", "标签切换", "日期过滤"];
const checks = ["重新打开会话", "切换到相邻页面", "清除筛选条件", "检查第一条和最后一条记录"];
const history: SessionPage = {
  messages: Array.from({ length: 48 }, (_, index) => {
    const topic = topics[index % topics.length];
    const check = checks[index % checks.length];
    const timestamp = Date.UTC(2026, 11, 10, 9, index);
    return [
      {
        seq: index * 2 + 1,
        role: "user",
        ts: new Date(timestamp).toISOString(),
        text: "第 " + (index + 1) + " 轮检查的是" + topic + "。可以说明怎样" + check + "，并核对当前会话的显示结果吗？",
      },
      {
        seq: index * 2 + 2,
        role: "assistant",
        ts: new Date(timestamp + 4000).toISOString(),
        text: "先在会话列表中选择需要检查的历史记录，记下页面上第一条和最后一条消息的顺序及时间，再执行“" +
          check + "”。操作结束后重新查看" + topic +
          "的结果，确认之前的提问和回答仍按原来顺序排列。最后查看记录数量，并检查本轮出现的中文、数字和标点是否完整。",
      },
    ];
  }).flat(),
  nextBefore: null,
  subagentHistory: [],
};

interface Peer {
  send(data: string | Buffer, cb: (err?: Error) => void): void;
  close(code: number, reason: string): void;
  once(event: "message", handler: (raw: Buffer) => void): void;
  terminate(): void;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function pauseAfterInflate() {
  const began = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const drained = Promise.withResolvers<void>();

  class PausedGunzip {
    readonly readable: ReadableStream<Uint8Array>;
    readonly writable: DecompressionStream["writable"];

    constructor(format: CompressionFormat) {
      const real = new NativeGunzip(format);
      this.writable = real.writable;
      this.readable = real.readable.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
        async transform(chunk, controller) {
          began.resolve();
          await release.promise;
          controller.enqueue(chunk);
        },
        flush() { drained.resolve(); },
      }));
    }
  }

  vi.stubGlobal("DecompressionStream", PausedGunzip);
  return { began: began.promise, release: release.resolve, drained: drained.promise };
}

async function write(peer: Peer, data: string | Buffer) {
  await new Promise<void>((resolve, reject) => peer.send(data, (error) => error ? reject(error) : resolve()));
}

async function exercise(closeDuringDecode: boolean) {
  vi.resetModules();
  const server = new WebSocketServer({ host: "127.0.0.1", port: 0, perMessageDeflate: false });
  const timers = vi.spyOn(globalThis, "setTimeout");
  const clients: WebSocket[] = [];
  const gate = pauseAfterInflate();

  try {
    await once(server, "listening");
    const address = server.address();
    expect(address.address).toBe("127.0.0.1");
    const page = new URL("http://127.0.0.1:" + address.port + "/");
    vi.stubGlobal("window", Object.assign(new EventTarget(), { location: page }));
    vi.stubGlobal("location", page);
    vi.stubGlobal("sessionStorage", { getItem: () => null });

    const wire: string[] = [];
    const wireTail = Promise.withResolvers<void>();
    const closed = Promise.withResolvers<{ code: number; clean: boolean }>();
    class TracedSocket extends NativeSocket {
      constructor(url: string) {
        if (new URL(url).host !== page.host) throw new Error("Unexpected WebSocket endpoint");
        super(url);
        clients.push(this);
        this.addEventListener("message", (event) => {
          if (typeof event.data === "string") {
            const msg = JSON.parse(event.data);
            wire.push(msg.type === "event" ? "event:" + msg.payload : msg.type);
            if (msg.name === tailName) wireTail.resolve();
          } else {
            const bytes = new Uint8Array(event.data);
            wire.push("binary:" + Buffer.from(bytes.subarray(0, 2)).toString("hex"));
          }
        });
        this.addEventListener("close", (event) => {
          wire.push("close:" + event.code);
          closed.resolve({ code: event.code, clean: event.wasClean });
        });
      }
    }
    vi.stubGlobal("WebSocket", TracedSocket);

    const request = Promise.withResolvers<{ peer: Peer; id: number; path: string; command: string }>();
    server.on("connection", (peer: Peer, incoming: { url: string }) => {
      const hello = { type: "hello", version: "1.2.9", protocol: 2, encoding: "gzip" };
      peer.send(JSON.stringify(hello), () => {});
      peer.once("message", (raw) => {
        const message = JSON.parse(raw.toString());
        request.resolve({ peer, id: message.id, path: incoming.url, command: message.cmd });
      });
    });

    const transport = await import("./transport");
    const deliveredTail = Promise.withResolvers<void>();
    const events: string[] = [];
    await transport.listen<string>(tailName, ({ payload }) => {
      events.push(payload);
      deliveredTail.resolve();
    });
    expect(await transport.serverVersion()).toBe("1.2.9");
    const outcome = transport.invoke<SessionPage>("load_session_page", { engine: "codex", sessionId: "known", limit: 100 })
      .then((value) => ({ value }), (error: Error) => ({ error: error.message }));
    const { peer, id, path, command } = await request.promise;
    expect(command).toBe("load_session_page");
    const offer = new URL(path, page).searchParams;
    expect([offer.get("protocol"), offer.get("encoding")]).toEqual(["2", "gzip"]);
    const json = Buffer.from(JSON.stringify({ type: "response", id, ok: true, payload: history }), "utf8");
    expect(json.length).toBeGreaterThanOrEqual(16 * 1024);
    expect(json.length).toBeLessThanOrEqual(16 * 1024 * 1024);
    expect(json.length).toBeGreaterThanOrEqual(24 * 1024);
    expect(json.length).toBeLessThanOrEqual(64 * 1024);
    const gzipped = gzipSync(json, { level: constants.Z_BEST_SPEED });
    expect(gzipped.length).toBeLessThan(json.length);
    await write(peer, gzipped);
    await write(peer, JSON.stringify({ type: "event", name: tailName, payload: "last" }));
    await Promise.all([gate.began, wireTail.promise]);
    let close: { code: number; clean: boolean } | null = null;
    if (closeDuringDecode) {
      peer.close(1000, "finished");
      close = await closed.promise;
    }
    gate.release();
    await gate.drained;
    await nextTask();
    const result = await outcome;
    await Promise.race([deliveredTail.promise, sleep(150)]);
    const receivedPage = "value" in result ? result.value : undefined;
    const delivery = {
      receivedMessages: receivedPage?.messages.length ?? 0,
      historyMatches: isDeepStrictEqual(receivedPage, history),
      tailMatches: isDeepStrictEqual(events, ["last"]),
    };
    console.info("loopback result", JSON.stringify({
      jsonBytes: json.length, gzipBytes: gzipped.length, expectedMessages: history.messages.length, ...delivery, wire,
    }));
    expect(wire).toEqual(closeDuringDecode
      ? ["hello", "binary:1f8b", "event:last", "close:1000"]
      : ["hello", "binary:1f8b", "event:last"]);
    if (closeDuringDecode) expect(close).toEqual({ code: 1000, clean: true });
    if ("error" in result) expect(result.error).toBe("web bridge disconnected");
    return delivery;
  } finally {
    gate.release();
    for (const socket of clients) socket.onclose = null;
    for (const peer of server.clients) peer.terminate();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    for (const [index, [, delay]] of timers.mock.calls.entries()) {
      if (delay === 1000) clearTimeout(timers.mock.results[index].value);
    }
  }
}

it("delivers real loopback gzip and tail while the connection remains open", async () => {
  expect(await exercise(false)).toEqual({ receivedMessages: history.messages.length, historyMatches: true, tailMatches: true });
});

it("delivers both frames received before a real graceful loopback close", async () => {
  expect(await exercise(true)).toEqual({ receivedMessages: history.messages.length, historyMatches: true, tailMatches: true });
});
