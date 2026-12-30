import { decodeRemoteFrame } from "./remote-wire";

const MAX_QUEUED_FRAMES = 256;
const MAX_QUEUED_BYTES = 32 * 1024 * 1024;
const OPEN_TIMEOUT_MS = 30_000;
const DECODE_TIMEOUT_MS = 10_000;
const DRAIN_TIMEOUT_MS = 5_000;

interface Receiver {
  onOpen: () => void;
  onMessage: (text: string) => boolean | undefined;
  /** Optional fast-path predicate for plain text frames whose per-request
   *  routing does not depend on an unrelated in-flight binary decode. */
  canDeliverImmediately?: (text: string) => boolean;
  disableGzip: () => void;
  onClose: () => void;
}

/** One ordered receive chain per socket. Only a normal drain can deliver old frames. */
export function receiveRemoteFrames(ws: WebSocket, offerGzip: boolean, receiver: Receiver) {
  const lifetime = new AbortController();
  const { signal } = lifetime;
  const openTimer = setTimeout(() => {
    finish();
    if (ws.readyState === WebSocket.CONNECTING) ws.close();
  }, OPEN_TIMEOUT_MS);
  let gzip = false;
  let received = Promise.resolve();
  let queued = 0;
  let queuedBytes = 0;
  let drainTimer: ReturnType<typeof setTimeout> | undefined;
  let decodeTimer: ReturnType<typeof setTimeout> | undefined;

  function finish() {
    if (signal.aborted) return;
    lifetime.abort();
    clearTimeout(openTimer);
    clearTimeout(drainTimer);
    clearTimeout(decodeTimer);
    receiver.onClose();
  }

  function drain() {
    if (signal.aborted || drainTimer !== undefined) return;
    drainTimer = setTimeout(fail, DRAIN_TIMEOUT_MS);
    void received.then(finish);
  }

  // If the queue cannot make progress, do not wait for a close handshake or
  // for the decoder to settle. A late callback must not reach the next socket.
  function fail() {
    if (signal.aborted) return;
    receiver.disableGzip();
    finish();
    if (ws.readyState === WebSocket.OPEN) ws.close();
  }

  function handleDeliveryError() {
    if (signal.aborted) return;
    // The corrupt reply has no usable request id. Preserve other responses
    // already received, then reject unanswered requests and retry as text.
    receiver.disableGzip();
    drain();
    if (ws.readyState === WebSocket.OPEN) ws.close();
  }

  function deliverText(text: string) {
    if (signal.aborted) return;
    try {
      const negotiated = receiver.onMessage(text);
      if (negotiated !== undefined) gzip = offerGzip && negotiated;
    } catch {
      handleDeliveryError();
    }
  }

  async function deliver(data: string | ArrayBuffer) {
    if (signal.aborted) return;
    try {
      let text: string;
      if (typeof data === "string") {
        text = data;
      } else {
        decodeTimer = setTimeout(fail, DECODE_TIMEOUT_MS);
        text = await decodeRemoteFrame(data, gzip, signal);
        if (signal.aborted) return;
      }
      const negotiated = receiver.onMessage(text);
      if (negotiated !== undefined) gzip = offerGzip && negotiated;
    } catch {
      handleDeliveryError();
    } finally {
      clearTimeout(decodeTimer);
    }
  }

  // Older relays also send ordinary UTF-8 JSON as bytes.
  ws.binaryType = "arraybuffer";
  ws.onopen = () => {
    if (signal.aborted) return;
    clearTimeout(openTimer);
    receiver.onOpen();
  };
  ws.onclose = drain;
  ws.onmessage = ({ data }: MessageEvent<string | ArrayBuffer>) => {
    if (signal.aborted || drainTimer !== undefined) return;
    // Plain text frames need no async decode step. Deliver them synchronously
    // when nothing is ahead in the queue, or when the receiver explicitly marks
    // a frame as independent of an in-flight binary decode (e.g. chunked text
    // export frames arriving alongside a concurrent gzip history page).
    if (typeof data === "string" && (queued === 0 || receiver.canDeliverImmediately?.(data))) {
      deliverText(data);
      return;
    }
    const size = typeof data === "string" ? data.length * 2 : data.byteLength;
    // Bound the backlog, not an individual legacy text reply. The desktop
    // falls back to text even for a single page larger than the gzip limit.
    if (queued >= MAX_QUEUED_FRAMES || (queued > 0 && queuedBytes + size > MAX_QUEUED_BYTES)) {
      fail();
      return;
    }
    queued++;
    queuedBytes += size;
    received = received.then(() => deliver(data)).finally(() => {
      queued--;
      queuedBytes -= size;
    });
  };
}
