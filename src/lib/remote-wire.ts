export const REMOTE_PROTOCOL = 2;
const MAX_DECODED_BYTES = 16 * 1024 * 1024;

export async function decodeRemoteFrame(data: ArrayBuffer, gzip: boolean): Promise<string> {
  const bytes = new Uint8Array(data);
  if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return new TextDecoder().decode(bytes);
  if (!gzip || data.byteLength > MAX_DECODED_BYTES) throw new Error("Invalid remote gzip frame");

  const source = new ReadableStream<Uint8Array<ArrayBuffer>>({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });
  const stream = source.pipeThrough(new DecompressionStream("gzip"));
  const reader = stream.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const chunks: string[] = [];
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > MAX_DECODED_BYTES) {
        await reader.cancel();
        throw new Error("Remote gzip response exceeds the decoded size limit");
      }
      chunks.push(decoder.decode(value, { stream: true }));
    }
    chunks.push(decoder.decode());
    return chunks.join("");
  } finally {
    reader.releaseLock();
  }
}
