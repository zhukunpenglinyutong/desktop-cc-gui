import { gzipSync } from "node:zlib";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// jsdom has no __TAURI_INTERNALS__, so transport.ts runs as the web client.

async function loadTransport() {
  vi.resetModules();
  return import("./transport");
}

beforeEach(() => {
  sessionStorage.clear();
  window.history.replaceState(null, "", "/");
});

afterEach(() => {
  sessionStorage.clear();
  window.history.replaceState(null, "", "/");
});

describe("web access token", () => {
  it("takes the token from the URL, then removes it from the address bar", async () => {
    window.history.replaceState(null, "", "/?token=abc123&view=chat#tab");
    const { webToken } = await loadTransport();
    expect(webToken).toBe("abc123");
    // Gone from what third parties, history and screenshots can read…
    expect(window.location.search).toBe("?view=chat");
    expect(window.location.hash).toBe("#tab");
    expect(window.location.href).not.toContain("abc123");
  });

  it("keeps working after a reload of the cleaned URL", async () => {
    window.history.replaceState(null, "", "/?token=abc123");
    await loadTransport();
    expect(window.location.search).toBe("");
    // …the reload sees no token in the URL and reads the tab's session copy.
    const { webToken } = await loadTransport();
    expect(webToken).toBe("abc123");
  });

  it("prefers a fresh URL token over the stored one", async () => {
    window.history.replaceState(null, "", "/?token=old");
    await loadTransport();
    window.history.replaceState(null, "", "/?token=new");
    const { webToken } = await loadTransport();
    expect(webToken).toBe("new");
  });
});

it("isolates concurrent export chunks and rejects out-of-order, truncated, or disconnected snapshots", async () => {
  let socket!: Socket;
  class Socket {
    static OPEN = 1;
    readyState = 1;
    onopen!: () => void;
    onclose!: () => void;
    onmessage!: (e: { data: string }) => void;
    constructor() { socket = this; }
    send() {}
    receive(frame: object) { this.onmessage({ data: JSON.stringify(frame) }); }
    disconnect() { this.readyState = 3; this.onclose(); }
  }
  vi.useFakeTimers();
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const first = invoke("load_all_session_messages");
    socket.onopen();
    const second = invoke("load_all_session_messages");
    const missingLast = invoke("load_all_session_messages");
    const dropped = invoke("load_all_session_messages");
    await Promise.resolve();
    socket.receive({ type: "exportChunk", id: 1, index: 0, payload: '["中文' });
    socket.receive({ type: "exportChunk", id: 2, index: 1, payload: '[]' });
    socket.receive({ type: "exportChunk", id: 1, index: 1, payload: '🙂"]' });
    socket.receive({ type: "response", id: 1, ok: true, chunked: true, chunks: 2 });
    await expect(first).resolves.toEqual(["中文🙂"]);
    await expect(second).rejects.toThrow("Invalid export chunk");

    // Missing final chunk (count mismatch) fails cleanly and does not return partial data.
    socket.receive({ type: "exportChunk", id: 3, index: 0, payload: '["part"]' });
    socket.receive({ type: "response", id: 3, ok: true, chunked: true, chunks: 2 });
    await expect(missingLast).rejects.toThrow("Invalid export snapshot");

    const noCount = invoke("load_all_session_messages");
    await Promise.resolve();
    socket.receive({ type: "exportChunk", id: 5, index: 0, payload: "[]" });
    socket.receive({ type: "response", id: 5, ok: true, chunked: true });
    await expect(noCount).rejects.toThrow("Invalid export snapshot");

    // Mid-stream disconnect rejects pending chunked export and releases state.
    socket.receive({ type: "exportChunk", id: 4, index: 0, payload: '[{"role":"user"' });
    const disconnected = socket;
    socket.disconnect();
    await expect(dropped).rejects.toThrow("web bridge disconnected");

    // Complete the retry while this test still owns the WebSocket constructor.
    await vi.advanceTimersToNextTimerAsync();
    expect(socket).not.toBe(disconnected);
    socket.onopen();
  } finally {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});

it("replays a chunked host export snapshot through transport into Markdown formatting", async () => {
  const { formatSessionMarkdown } = await import("@/features/chat/export-markdown");
  let socket!: Socket;
  class Socket {
    static OPEN = 1;
    readyState = 1;
    onopen!: () => void;
    onclose!: () => void;
    onmessage!: (e: { data: string }) => void;
    sent: string[] = [];
    constructor() { socket = this; }
    send(raw: string) { this.sent.push(raw); }
    receive(frame: object) { this.onmessage({ data: JSON.stringify(frame) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const pending = invoke<import("@/lib/ipc").Message[]>("load_all_session_messages", {
      engine: "codex",
      sessionId: "s-chunk",
      workspacePath: "/ws",
      includeTools: true,
      includeThinking: false,
      chunked: true,
    });
    socket.onopen();
    await Promise.resolve();
    const req = JSON.parse(socket.sent[0]) as { id: number; cmd: string; args: { chunked: boolean } };
    expect(req.cmd).toBe("load_all_session_messages");
    expect(req.args.chunked).toBe(true);

    const hostSnapshot = JSON.stringify([
      { seq: 1, role: "user", text: "检查大日志 中文🙂", ts: "1700000000000", images: ["", ""] },
      {
        seq: 2,
        role: "tool",
        text: "bash",
        args: { cmd: "cat huge.log" },
        result: "A".repeat(10_000),
        resultOmitted: 42,
        ts: null,
      },
      { seq: 3, role: "assistant", text: "已检查完成", ts: null },
    ]);
    const chunkSize = 1024;
    let index = 0;
    for (let offset = 0; offset < hostSnapshot.length; offset += chunkSize) {
      socket.receive({
        type: "exportChunk",
        id: req.id,
        index: index++,
        payload: hostSnapshot.slice(offset, offset + chunkSize),
      });
    }
    socket.receive({ type: "response", id: req.id, ok: true, chunked: true, chunks: index });

    const messages = await pending;
    const { markdown, exportedCount } = formatSessionMarkdown(
      {
        engine: "codex",
        sessionId: "s-chunk",
        workspacePath: "/ws",
        title: "Chunk replay",
        customTitle: null,
      },
      messages,
      { includeTools: true, includeThinking: false },
      {
        untitledSession: "Untitled",
        metaEngine: "Engine",
        metaWorkspace: "Workspace",
        metaSessionId: "Session ID",
        metaExportedAt: "Exported",
        roleUser: "User",
        roleAssistant: "Assistant",
        thinkingSummary: "Thinking",
        toolSummary: (name) => `Tool: ${name}`,
        toolArgsLabel: "Arguments",
        toolResultLabel: "Result",
        toolOutputTruncated: (n) => `${n} chars truncated`,
        attachedImages: (n) => `${n} images attached`,
        compactedMarker: "Compacted",
      },
      new Date(2026, 0, 2, 3, 4, 5),
    );
    expect(exportedCount).toBe(3);
    expect(markdown).toContain("检查大日志 中文🙂");
    expect(markdown).toContain("2 images attached");
    expect(markdown).toContain("42 chars truncated");
    expect(markdown).toContain("已检查完成");
  } finally {
    vi.unstubAllGlobals();
  }
});

it("handles >18 MiB burst of text export chunks without disconnecting or disabling gzip", async () => {
  let socket!: Socket;
  class Socket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSED = 3;
    readyState = 1;
    binaryType = "blob";
    onopen!: () => void;
    onclose!: () => void;
    onmessage!: (e: { data: string | ArrayBuffer }) => void;
    sent: string[] = [];
    closed = false;
    constructor(public url: string) { socket = this; }
    send(raw: string) { this.sent.push(raw); }
    close() { this.closed = true; this.readyState = 3; this.onclose?.(); }
    receive(frame: string | ArrayBuffer) { this.onmessage({ data: frame }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const pending = invoke<Array<{ seq: number; role: string; text: string }>>(
      "load_all_session_messages",
      { engine: "claude", sessionId: "huge", workspacePath: "/ws", chunked: true },
    );
    socket.onopen();
    socket.receive(JSON.stringify({ type: "hello", version: "1.3.2", protocol: 2, encoding: "gzip" }));
    await Promise.resolve();
    const req = JSON.parse(socket.sent[0]) as { id: number };

    // 72 × 256 KiB = 18 MiB raw JSON (> 32 MiB UTF-16 if buffered asynchronously).
    const body = "a".repeat(18 * 1024 * 1024);
    const snapshot = JSON.stringify([{ seq: 1, role: "assistant", text: body }]);
    const chunkSize = 256 * 1024;
    let index = 0;
    for (let offset = 0; offset < snapshot.length; offset += chunkSize) {
      socket.receive(JSON.stringify({
        type: "exportChunk",
        id: req.id,
        index: index++,
        payload: snapshot.slice(offset, offset + chunkSize),
      }));
    }
    expect(index).toBeGreaterThanOrEqual(72);
    socket.receive(JSON.stringify({ type: "response", id: req.id, ok: true, chunked: true, chunks: index }));

    const result = await pending;
    expect(socket.closed).toBe(false);
    expect(result).toHaveLength(1);
    expect(result[0].text.length).toBe(body.length);

    // Also verifies single-frame gzip binary export decodes cleanly and >256 text
    // chunks survive synchronously on the same gzip-negotiated connection.
    const second = invoke<Array<{ seq: number; text: string }>>("load_all_session_messages", { chunked: true });
    await Promise.resolve();
    const req2 = JSON.parse(socket.sent[1]) as { id: number };
    const gzPayload = JSON.stringify([{ seq: 1, text: "gzip-ok ".repeat(5000) }]);
    const gzChunk = Uint8Array.from(
      gzipSync(JSON.stringify({ type: "exportChunk", id: req2.id, index: 0, payload: gzPayload })),
    ).buffer;
    socket.receive(gzChunk);
    socket.receive(JSON.stringify({ type: "response", id: req2.id, ok: true, chunked: true, chunks: 1 }));
    await expect(second).resolves.toEqual([{ seq: 1, text: "gzip-ok ".repeat(5000) }]);
    expect(socket.closed).toBe(false);

    // >256 text chunks (above MAX_QUEUED_FRAMES) still succeed without tripping queue limits.
    const third = invoke<string[]>("load_all_session_messages", { chunked: true });
    await Promise.resolve();
    const req3 = JSON.parse(socket.sent[2]) as { id: number };
    const manyParts = Array.from({ length: 300 }, (_, i) => (i === 0 ? '["' : i === 299 ? '"]' : "a"));
    manyParts.forEach((payload, i) => {
      socket.receive(JSON.stringify({ type: "exportChunk", id: req3.id, index: i, payload }));
    });
    socket.receive(JSON.stringify({ type: "response", id: req3.id, ok: true, chunked: true, chunks: manyParts.length }));
    await expect(third).resolves.toEqual(["a".repeat(298)]);
    expect(socket.closed).toBe(false);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("refreshes the idle timeout on each exportChunk and rejects stalled chunked exports", async () => {
  vi.useFakeTimers();
  let socket!: Socket;
  class Socket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSED = 3;
    readyState = 1;
    onopen!: () => void;
    onclose!: () => void;
    onmessage!: (e: { data: string }) => void;
    closed = false;
    constructor() { socket = this; }
    send() {}
    close() { this.closed = true; this.readyState = 3; this.onclose?.(); }
    receive(frame: object) { this.onmessage({ data: JSON.stringify(frame) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const pending = invoke("load_all_session_messages", { chunked: true });
    socket.onopen();
    await vi.advanceTimersByTimeAsync(0);

    // Chunk arriving at 45s resets the 60s idle deadline so active exports survive past 60s total.
    await vi.advanceTimersByTimeAsync(45_000);
    socket.receive({ type: "exportChunk", id: 1, index: 0, payload: '[{"role":"user"' });
    await vi.advanceTimersByTimeAsync(45_000);
    // Still alive (90s elapsed total, 45s since last chunk), then stalls past 60s idle.
    const settled = vi.fn();
    void pending.then(settled, (error: unknown) => settled(error));
    await vi.advanceTimersByTimeAsync(15_001);
    expect(settled).toHaveBeenCalledWith(expect.any(Error));
    expect(socket.closed).toBe(false);
    // Late chunks for the timed-out request are safely ignored and timers are cleared.
    socket.receive({ type: "exportChunk", id: 1, index: 1, payload: '}]' });
    socket.receive({ type: "response", id: 1, ok: true, chunked: true, chunks: 2 });
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});

it("delivers >18 MiB and >256 text exportChunks concurrently while a gzip binary decode is paused", async () => {
  const NativeGunzip = DecompressionStream;
  const decodeStarted = Promise.withResolvers<void>();
  const releaseDecode = Promise.withResolvers<void>();
  class PausedGunzip {
    readonly readable: ReadableStream<Uint8Array>;
    readonly writable: DecompressionStream["writable"];
    constructor(format: CompressionFormat) {
      const real = new NativeGunzip(format);
      this.writable = real.writable;
      this.readable = real.readable.pipeThrough(
        new TransformStream<Uint8Array, Uint8Array>({
          async transform(chunk, controller) {
            decodeStarted.resolve();
            await releaseDecode.promise;
            controller.enqueue(chunk);
          },
        }),
      );
    }
  }
  let socket!: Socket;
  class Socket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSED = 3;
    readyState = 1;
    binaryType = "blob";
    onopen!: () => void;
    onclose!: () => void;
    onmessage!: (e: { data: string | ArrayBuffer }) => void;
    sent: string[] = [];
    closed = false;
    constructor(public url: string) { socket = this; }
    send(raw: string) { this.sent.push(raw); }
    close() { this.closed = true; this.readyState = 3; this.onclose?.(); }
    receive(frame: string | ArrayBuffer) { this.onmessage({ data: frame }); }
  }
  vi.stubGlobal("DecompressionStream", PausedGunzip);
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke, listen } = await loadTransport();
    const events: string[] = [];
    await listen<string>("audit://order", ({ payload }) => events.push(payload));
    const pagePending = invoke<{ ok: string }>("load_session_page", { engine: "claude", sessionId: "p1", limit: 10 });
    const exportPending = invoke<Array<{ seq: number; text: string }>>(
      "load_all_session_messages",
      { engine: "claude", sessionId: "big", workspacePath: "/ws", chunked: true },
    );
    socket.onopen();
    socket.receive(JSON.stringify({ type: "hello", version: "1.3.2", protocol: 2, encoding: "gzip" }));
    await Promise.resolve();
    const pageReq = JSON.parse(socket.sent[0]) as { id: number };
    const exportReq = JSON.parse(socket.sent[1]) as { id: number };

    // Start decoding a gzip binary history page and pause mid-decode so queued > 0.
    const gzPage = Uint8Array.from(
      gzipSync(JSON.stringify({ type: "response", id: pageReq.id, ok: true, payload: { ok: "page-ready" } })),
    ).buffer;
    socket.receive(gzPage);
    await decodeStarted.promise;

    // An event whose payload mentions `"type":"exportChunk"` must still stay ordered behind the gzip frame.
    socket.receive(JSON.stringify({ type: "event", name: "audit://order", payload: '{"type":"exportChunk",}' }));
    expect(events).toEqual([]);

    // Burst 260 text exportChunks totalling >18 MiB (>32 MiB UTF-16) while gzip decode is still paused.
    const head = '[{"seq":1,"text":"';
    const tail = '"}]';
    const partSize = 80 * 1024;
    let index = 0;
    socket.receive(JSON.stringify({ type: "exportChunk", id: exportReq.id, index: index++, payload: head }));
    for (let i = 0; i < 258; i += 1) {
      socket.receive(JSON.stringify({ type: "exportChunk", id: exportReq.id, index: index++, payload: "x".repeat(partSize) }));
    }
    socket.receive(JSON.stringify({ type: "exportChunk", id: exportReq.id, index: index++, payload: tail }));
    socket.receive(JSON.stringify({ type: "response", id: exportReq.id, ok: true, chunked: true, chunks: index }));

    expect(socket.closed).toBe(false);
    expect(events).toEqual([]);

    // Release the paused gzip decode; both requests and the ordered event finish cleanly.
    releaseDecode.resolve();
    await expect(pagePending).resolves.toEqual({ ok: "page-ready" });
    const exported = await exportPending;
    expect(exported).toHaveLength(1);
    expect(exported[0].text.length).toBe(258 * partSize);
    expect(events).toEqual(['{"type":"exportChunk",}']);
    expect(socket.closed).toBe(false);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("drains prior gzip responses on malformed exportChunk and preserves completed chunked exports when prior gzip fails", async () => {
  // Case 1: Malformed text exportChunk arrives while a healthy gzip frame is paused ->
  // drains the healthy gzip frame, closes the socket, and disables gzip on reconnect.
  {
    const NativeGunzip = DecompressionStream;
    const decodeStarted = Promise.withResolvers<void>();
    const releaseDecode = Promise.withResolvers<void>();
    class PausedGunzip {
      readonly readable: ReadableStream<Uint8Array>;
      readonly writable: DecompressionStream["writable"];
      constructor(format: CompressionFormat) {
        const real = new NativeGunzip(format);
        this.writable = real.writable;
        this.readable = real.readable.pipeThrough(
          new TransformStream<Uint8Array, Uint8Array>({
            async transform(chunk, controller) {
              decodeStarted.resolve();
              await releaseDecode.promise;
              controller.enqueue(chunk);
            },
          }),
        );
      }
    }
    const sockets: Socket[] = [];
    class Socket {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 3;
      readyState = 1;
      binaryType = "blob";
      onopen!: () => void;
      onclose!: () => void;
      onmessage!: (e: { data: string | ArrayBuffer }) => void;
      sent: string[] = [];
      closed = false;
      constructor(public url: string) { sockets.push(this); }
      send(raw: string) { this.sent.push(raw); }
      close() { this.closed = true; this.readyState = 3; this.onclose?.(); }
      receive(frame: string | ArrayBuffer) { this.onmessage({ data: frame }); }
    }
    vi.stubGlobal("DecompressionStream", PausedGunzip);
    vi.stubGlobal("WebSocket", Socket);
    try {
      const { invoke } = await loadTransport();
      const pagePending = invoke<{ ok: string }>("load_session_page", { engine: "claude", sessionId: "p1", limit: 5 });
      const socket = sockets[0];
      socket.onopen();
      socket.receive(JSON.stringify({ type: "hello", version: "1.3.2", protocol: 2, encoding: "gzip" }));
      await Promise.resolve();
      const pageReq = JSON.parse(socket.sent[0]) as { id: number };
      socket.receive(
        Uint8Array.from(gzipSync(JSON.stringify({ type: "response", id: pageReq.id, ok: true, payload: { ok: "drained" } }))).buffer,
      );
      await decodeStarted.promise;

      // Corrupt exportChunk trips handleDeliveryError(), closing socket while draining the in-flight gzip reply.
      socket.receive('{"type":"exportChunk", broken');
      expect(socket.closed).toBe(true);
      releaseDecode.resolve();
      await expect(pagePending).resolves.toEqual({ ok: "drained" });
    } finally {
      vi.unstubAllGlobals();
    }
  }

  // Case 2: Prior gzip frame fails decompression while concurrent text exportChunks + response already arrived ->
  // failed gzip request rejects, while the already-received chunked export completes cleanly during drain.
  {
    const sockets: Socket[] = [];
    class Socket {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 3;
      readyState = 1;
      binaryType = "blob";
      onopen!: () => void;
      onclose!: () => void;
      onmessage!: (e: { data: string | ArrayBuffer }) => void;
      sent: string[] = [];
      closed = false;
      constructor(public url: string) { sockets.push(this); }
      send(raw: string) { this.sent.push(raw); }
      close() { this.closed = true; this.readyState = 3; this.onclose?.(); }
      receive(frame: string | ArrayBuffer) { this.onmessage({ data: frame }); }
    }
    vi.stubGlobal("DecompressionStream", class {
      constructor() { throw new TypeError("corrupt gzip decoder"); }
    });
    vi.stubGlobal("WebSocket", Socket);
    try {
      const { invoke } = await loadTransport();
      const pagePending = invoke("load_session_page", { engine: "claude", sessionId: "bad-gz", limit: 5 });
      const exportPending = invoke<Array<{ seq: number }>>("load_all_session_messages", { chunked: true });
      const socket = sockets[0];
      socket.onopen();
      socket.receive(JSON.stringify({ type: "hello", version: "1.3.2", protocol: 2, encoding: "gzip" }));
      await Promise.resolve();
      const exportReq = JSON.parse(socket.sent[1]) as { id: number };

      // Enqueue a gzip frame whose decode fails, immediately followed by the concurrent chunked export.
      socket.receive(Uint8Array.from(gzipSync(JSON.stringify({ type: "response", id: 1, ok: true, payload: {} }))).buffer);
      socket.receive(JSON.stringify({ type: "exportChunk", id: exportReq.id, index: 0, payload: '[{"seq":7}]' }));
      socket.receive(JSON.stringify({ type: "response", id: exportReq.id, ok: true, chunked: true, chunks: 1 }));

      const [pageResult, exportResult] = await Promise.allSettled([pagePending, exportPending]);
      expect(pageResult.status).toBe("rejected");
      expect(exportResult).toEqual({ status: "fulfilled", value: [{ seq: 7 }] });
      expect(socket.closed).toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  }
});

it("rejects an unchunked success after the same request has delivered a chunk", async () => {
  let socket!: Socket;
  class Socket {
    static OPEN = 1;
    readyState = 1;
    onopen!: () => void;
    onmessage!: (event: { data: string }) => void;
    constructor() { socket = this; }
    send() {}
    frame(frame: object) { this.onmessage({ data: JSON.stringify(frame) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const exp = invoke("load_all_session_messages", { chunked: true });
    socket.onopen();
    await Promise.resolve();
    socket.frame({ type: "exportChunk", id: 1, index: 0, payload: '[{"text":"Q1"}' });
    socket.frame({ type: "response", id: 1, ok: true, payload: [{ text: "A2" }] });
    await expect(exp).rejects.toThrow();

    // Hosts can still respond in a single frame if no chunks preceded it.
    const single = invoke("load_all_session_messages", { chunked: true });
    await Promise.resolve();
    socket.frame({ type: "response", id: 2, ok: true, payload: [{ text: "Q2" }] });
    await expect(single).resolves.toEqual([{ text: "Q2" }]);

    const failed = invoke("load_all_session_messages", { chunked: true });
    await Promise.resolve();
    socket.frame({ type: "exportChunk", id: 3, index: 0, payload: "[" });
    socket.frame({ type: "response", id: 3, ok: false, error: "export_incomplete" });
    await expect(failed).rejects.toThrow("export_incomplete");
  } finally {
    vi.unstubAllGlobals();
  }
});

it("acknowledges accepted export chunks, cancels only that read and drops late frames", async () => {
  let socket!: Socket;
  class Socket {
    static OPEN = 1;
    readyState = 1;
    onopen!: () => void;
    onmessage!: (e: { data: string }) => void;
    sent: unknown[] = [];
    constructor() { socket = this; }
    send(raw: string) { this.sent.push(JSON.parse(raw)); }
    receive(frame: object) { this.onmessage({ data: JSON.stringify(frame) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  try {
    const { invoke } = await loadTransport();
    const controller = new AbortController();
    const cmd = "load_all_session_messages";
    const pending = invoke(cmd, { chunked: true, windowed: true }, controller.signal);
    socket.onopen();
    const page = invoke("load_session_page");
    await Promise.resolve();
    socket.receive({ type: "exportChunk", id: 1, index: 0, payload: "[" });
    expect(socket.sent[2]).toEqual({ type: "exportAck", id: 1, cmd, args: { received: 1 } });
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(socket.sent[3]).toMatchObject({ type: "exportCancel", id: 1 });
    socket.receive({ type: "exportChunk", id: 1, index: 1, payload: "]" });
    socket.receive({ type: "response", id: 1, ok: true, chunked: true, chunks: 2 });
    socket.receive({ type: "response", id: 2, ok: true, payload: { messages: [] } });
    await expect(page).resolves.toEqual({ messages: [] });
    await expect(invoke(cmd, {}, controller.signal)).rejects.toMatchObject({ name: "AbortError" });
    expect(socket.sent).toHaveLength(4);
  } finally {
    vi.unstubAllGlobals();
  }
});
