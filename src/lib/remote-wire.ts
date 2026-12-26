export const REMOTE_PROTOCOL = 2;
const MAX_DECODED_BYTES = 16 * 1024 * 1024;
const INPUT_CHUNK_BYTES = 4096;

export async function decodeRemoteFrame(data: ArrayBuffer, gzip: boolean, signal?: AbortSignal): Promise<string> {
  if (signal?.aborted) throw new Error("Remote frame decoding cancelled");
  const bytes = new Uint8Array(data);
  const decoder = new TextDecoder("utf-8", { fatal: true });
  if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return decoder.decode(bytes);
  if (!gzip || data.byteLength > MAX_DECODED_BYTES) throw new Error("Invalid remote gzip frame");

  // A decoder can expand an entire input chunk before the first read resolves.
  // Feed small slices on demand so an oversized reply can be stopped early.
  let offset = 0;
  const source = new ReadableStream<Uint8Array<ArrayBuffer>>({
    pull(controller) {
      const chunk = bytes.subarray(offset, offset + INPUT_CHUNK_BYTES);
      offset += chunk.length;
      controller.enqueue(chunk);
      if (offset === bytes.length) controller.close();
    },
  });
  const stream = source.pipeThrough(new DecompressionStream("gzip"));
  const reader = stream.getReader();
  // Cancelling an already errored stream rejects with the original read error.
  const cancel = () => void reader.cancel().catch(() => {});
  signal?.addEventListener("abort", cancel, { once: true });
  const chunks: string[] = [];
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (signal?.aborted) throw new Error("Remote frame decoding cancelled");
      if (done) break;
      length += value.byteLength;
      if (length > MAX_DECODED_BYTES) {
        throw new Error("Remote gzip response exceeds the decoded size limit");
      }
      chunks.push(decoder.decode(value, { stream: true }));
    }
    chunks.push(decoder.decode());
    return chunks.join("");
  } catch (error) {
    if (!signal?.aborted) cancel();
    throw error;
  } finally {
    signal?.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}
