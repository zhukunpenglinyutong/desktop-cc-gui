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

    // Mid-stream disconnect rejects pending chunked export and releases state.
    socket.receive({ type: "exportChunk", id: 4, index: 0, payload: '[{"role":"user"' });
    socket.disconnect();
    await expect(dropped).rejects.toThrow("web bridge disconnected");
  } finally {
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
