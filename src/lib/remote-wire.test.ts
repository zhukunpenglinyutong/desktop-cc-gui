// @vitest-environment node
import { gzipSync } from "node:zlib";
import { afterEach, expect, it, vi } from "vitest";
import { decodeRemoteFrame } from "./remote-wire";

const limit = 16 * 1024 * 1024;
const compress = (text: string | Uint8Array) => Uint8Array.from(gzipSync(text)).buffer;

afterEach(() => vi.unstubAllGlobals());

it("feeds gzip in bounded chunks and preserves UTF-8 across output boundaries", async () => {
  const sizes: number[] = [];
  const Gunzip = DecompressionStream;
  vi.stubGlobal("DecompressionStream", class {
    readonly readable;
    readonly writable;
    constructor(format: CompressionFormat) {
      const real = new Gunzip(format);
      const trace = new TransformStream<Uint8Array<ArrayBuffer>, Uint8Array<ArrayBuffer>>({
        transform(chunk, controller) {
          sizes.push(chunk.byteLength);
          controller.enqueue(chunk);
        },
      });
      this.writable = trace.writable;
      this.readable = trace.readable.pipeThrough(real);
    }
  });
  const text = "x".repeat(16383) + "🐾中文".repeat(300_000);
  const frame = compress(text);
  expect(frame.byteLength).toBeGreaterThan(4096);
  expect(await decodeRemoteFrame(frame, true)).toBe(text);
  expect(Math.max(...sizes)).toBeLessThanOrEqual(4096);
});

it("accepts exactly 16 MiB and stops at the first excess byte", async () => {
  const text = "a".repeat(limit);
  expect((await decodeRemoteFrame(compress(text), true)).length).toBe(limit);
  await expect(decodeRemoteFrame(compress(text + "a"), true)).rejects.toThrow(/size limit/);
});

it("requires negotiation, a complete gzip stream and valid UTF-8 on both byte paths", async () => {
  const frame = compress("{}");
  await expect(decodeRemoteFrame(frame, false)).rejects.toThrow();
  await expect(decodeRemoteFrame(frame.slice(0, -5), true)).rejects.toThrow();
  const invalid = Uint8Array.of(0xff);
  await expect(decodeRemoteFrame(compress(invalid), true)).rejects.toThrow();
  await expect(decodeRemoteFrame(invalid.buffer, true)).rejects.toThrow();
});

it("cancels the stream without waiting for a stalled decoder", async () => {
  const started = Promise.withResolvers<void>();
  const cancel = vi.fn();
  vi.stubGlobal("DecompressionStream", class {
    readonly writable = new WritableStream();
    readonly readable = new ReadableStream({ pull: () => started.resolve(), cancel });
  });
  const controller = new AbortController();
  const read = decodeRemoteFrame(compress("{}"), true, controller.signal);
  await started.promise;
  controller.abort();
  await expect(read).rejects.toThrow();
  expect(cancel).toHaveBeenCalledOnce();
});
