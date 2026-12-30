import i18n from "i18next";
import { REMOTE_PROTOCOL } from "./remote-wire";
import { receiveRemoteFrames } from "./remote-receiver";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen, type UnlistenFn } from "@tauri-apps/api/event";
import { RemoteHistoryCache } from "./remote-history-cache";

/**
 * Transport layer: identical invoke/listen surface as the Tauri IPC API, but
 * routed over the web-access WebSocket bridge when the app runs in a plain
 * browser (no __TAURI_INTERNALS__). See src-tauri/src/web.rs for the protocol.
 */
export const isWeb =
  typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window);

const WEB_TOKEN_STORAGE_KEY = "ccgui-next.webToken";

/**
 * Token issued by the desktop on web-access start. It arrives in the URL
 * (`?token=`), then moves to this tab's sessionStorage and leaves the address
 * bar: a token left in `location.href` ends up in history, screenshots, and
 * anything that reports the page URL. A reload of the cleaned URL reads the
 * session copy; a fresh link with a token always wins.
 */
function takeWebToken(): string | null {
  if (!isWeb) return null;
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get("token");
  if (fromUrl) {
    try {
      sessionStorage.setItem(WEB_TOKEN_STORAGE_KEY, fromUrl);
    } catch {
      // Storage disabled: the token still works for this page load.
    }
    url.searchParams.delete("token");
    window.history.replaceState(window.history.state, "", url.pathname + url.search + url.hash);
    return fromUrl;
  }
  try {
    return sessionStorage.getItem(WEB_TOKEN_STORAGE_KEY);
  } catch {
    return null;
  }
}

export const webToken: string | null = takeWebToken();

type Listener = (payload: unknown) => unknown;

interface PendingReq {
  cmd: string;
  handedOff: boolean;
  exportChunks?: string[];
  acknowledge?: (received: number) => void;
  touch?: () => void;
  resolve: (v: unknown) => void;
  reject: (e: Error) => void;
}

/** The socket accepted a send, but closed without a receipt. Never replay it. */
export class SendDeliveryUnknownError extends Error {
  readonly code = "CCGUI_SEND_DELIVERY_UNKNOWN";
}

const reconnectListeners = new Set<() => void>();

/** Local bridge lifetime only. No subscription or new event on the wire. */
export function onWebReconnect(check: () => void): () => void {
  reconnectListeners.add(check);
  return () => { reconnectListeners.delete(check); };
}

const RETRY_MAX_MS = 10_000;
const HISTORY_TIMEOUT_MS = 60_000;

function disconnected() {
  return new Error(i18n.t("common.webDisconnected") || "web bridge disconnected");
}

function invalidResponse() {
  return new Error(i18n.t("common.webInvalidResponse") || "Invalid web bridge response");
}

const EXPORT_CHUNK_HEAD_RE =
  /^\s*\{(?:\s*"(?:id|index)"\s*:\s*\d+\s*,)*\s*"type"\s*:\s*"exportChunk"\s*,/;

/** Inspect only the tiny envelope prefix so chunked text export frames can be
 *  routed by request id without queuing behind an unrelated gzip decode. */
function isTextExportChunkFrame(text: string): boolean {
  return EXPORT_CHUNK_HEAD_RE.test(text.slice(0, 96));
}

function reportListenerError(error: unknown) {
  console.error("Remote event listener failed", error);
}

class WebBridge {
  private ws: WebSocket | null = null;
  private openGate: Promise<void> | null = null;
  private openResolve: (() => void) | null = null;
  private closeGate: Promise<void> | null = null;
  private nextId = 1;
  private pending = new Map<number, PendingReq>();
  private listeners = new Map<string, Set<Listener>>();
  private retryMs = 1000;
  private versionValue: string | null = null;
  private versionWaiters: ((v: string | null) => void)[] = [];
  private allowGzip = true;

  /** Connect if needed; resolves once the socket is open. */
  private ensure(): Promise<void> {
    if (this.ws) {
      if (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING) {
        return this.openGate!;
      }
      return this.closeGate!.then(() => this.ensure());
    }
    const proto = location.protocol === "https:" ? "wss" : "ws";
    const params = new URLSearchParams({ token: webToken ?? "" });
    const offerGzip = this.allowGzip && typeof DecompressionStream === "function";
    if (offerGzip) {
      params.set("protocol", String(REMOTE_PROTOCOL));
      params.set("encoding", "gzip");
    }
    const ws = new WebSocket(`${proto}://${location.host}/ws?${params}`);
    this.ws = ws;
    const { promise, resolve } = Promise.withResolvers<void>();
    const { promise: closeGate, resolve: resolveClose } = Promise.withResolvers<void>();
    this.openGate = promise;
    this.openResolve = resolve;
    this.closeGate = closeGate;
    receiveRemoteFrames(ws, offerGzip, {
      onOpen: () => {
        this.retryMs = 1000;
        resolve();
        for (const check of reconnectListeners) check();
      },
      onMessage: (text) => this.onMessage(text),
      canDeliverImmediately: isTextExportChunkFrame,
      disableGzip: () => { this.allowGzip = false; },
      onClose: () => {
        try {
          this.onClose(ws);
        } finally {
          resolveClose();
        }
      },
    });
    return promise;
  }

  private onMessage(text: string): boolean | undefined {
    const msg: {
      type?: string;
      version?: string;
      protocol?: number;
      encoding?: string;
      id?: unknown;
      ok?: boolean;
      index?: number;
      chunked?: boolean;
      chunks?: number;
      payload?: unknown;
      error?: unknown;
      name?: string;
    } = JSON.parse(text);
    if (!msg || typeof msg !== "object") throw invalidResponse();
    if (msg.type === "hello") {
      this.versionValue = typeof msg.version === "string" ? msg.version : null;
      for (const w of this.versionWaiters.splice(0)) w(this.versionValue);
      return msg.protocol === REMOTE_PROTOCOL && msg.encoding === "gzip";
    }
    if (msg.type === "response" || msg.type === "exportChunk" || "id" in msg) {
      // The bridge echoes our numeric id. Never coerce true, arrays or null
      // into the id of a different request.
      const id = msg.id;
      if (typeof id !== "number" || !Number.isSafeInteger(id) || id <= 0 || id >= this.nextId) {
        throw invalidResponse();
      }
      const entry = this.pending.get(id);
      if (!entry) return; // Duplicate or late response to a timed-out read.
      if (msg.type === "exportChunk") {
        if (entry.exportChunks && entry.exportChunks.length === msg.index && typeof msg.payload === "string") {
          entry.exportChunks.push(msg.payload);
          entry.acknowledge?.(entry.exportChunks.length);
          entry.touch?.();
        } else {
          this.pending.delete(id);
          entry.reject(new Error("Invalid export chunk"));
        }
        return;
      }
      this.pending.delete(id);
      if (msg.type !== "response") {
        entry.reject(invalidResponse());
      } else if (msg.ok === true && msg.chunked === true) {
        const received = entry.exportChunks?.length ?? 0;
        if (
          !entry.exportChunks ||
          received === 0 || received !== msg.chunks
        ) {
          entry.reject(new Error("Invalid export snapshot"));
        } else {
          try {
            entry.resolve(JSON.parse(entry.exportChunks.join("")));
          } catch {
            entry.reject(new Error("Invalid export snapshot"));
          }
        }
      } else if (msg.ok === true && "payload" in msg && !entry.exportChunks?.length) {
        entry.resolve(msg.payload);
      } else if (msg.ok === false && typeof msg.error === "string") {
        entry.reject(new Error(msg.error));
      } else {
        entry.reject(invalidResponse());
      }
      return;
    }
    if (msg.type !== "event" || typeof msg.name !== "string") throw invalidResponse();
    const subs = this.listeners.get(msg.name);
    if (!subs) return;
    for (const cb of subs) {
      try {
        // Never await subscribers here: one may be waiting for a later frame.
        const result = cb(msg.payload);
        if (result != null) void Promise.resolve(result).catch(reportListenerError);
      } catch (error) {
        reportListenerError(error);
      }
    }
  }

  private onClose(ws: WebSocket) {
    if (this.ws !== ws) return;
    this.ws = null;
    this.openGate = null;
    this.closeGate = null;
    // Release waiters parked in ensure(); invoke re-checks readyState and
    // throws instead of hanging when the socket never opened.
    this.openResolve?.();
    this.openResolve = null;
    const error = disconnected();
    for (const entry of this.pending.values()) {
      entry.reject(entry.cmd === "send_message" && entry.handedOff
        ? new SendDeliveryUnknownError(error.message)
        : error);
    }
    this.pending.clear();
    // If no hello ever arrived (e.g. wrong token → 403), release version
    // waiters so the About/status bar UI does not hang on "…".
    if (this.versionValue === null) {
      for (const w of this.versionWaiters.splice(0)) w(null);
    }
    // Keep retrying: the desktop may have restarted the bridge.
    const delay = this.retryMs;
    this.retryMs = Math.min(this.retryMs * 2, RETRY_MAX_MS);
    setTimeout(() => void this.ensure(), delay);
  }

  async invoke<T>(cmd: string, args?: Record<string, unknown>, signal?: AbortSignal): Promise<T> {
    signal?.throwIfAborted();
    await this.ensure();
    signal?.throwIfAborted();
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      throw disconnected();
    }
    const id = this.nextId++;
    const socket = this.ws;
    const windowed = cmd === "load_all_session_messages" && args?.chunked === true && args.windowed === true;
    // Receipts and cancellation belong to this connection only. Older hosts
    // ignore non-invoke frames and can still finish a legacy chunked export.
    const control = (type: "exportAck" | "exportCancel", received?: number) => {
      if (windowed && socket.readyState === WebSocket.OPEN) {
        socket.send(JSON.stringify({ type, id, cmd, args: { received } }));
      }
    };
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    const abort = () => {
      if (this.pending.delete(id)) reject(new DOMException("Aborted", "AbortError"));
    };
    // A long-running command can legitimately wait for user input. Only
    // history reads (including chunked full-session export) have a response
    // deadline, and nothing is auto-replayed.
    const isHistoryRead =
      cmd === "load_session_page" ||
      cmd === "load_remote_session_page" ||
      cmd === "load_all_session_messages";
    let timer: ReturnType<typeof setTimeout> | undefined;
    const armTimeout = isHistoryRead
      ? () => {
          clearTimeout(timer);
          timer = setTimeout(() => {
            this.pending.delete(id);
            reject(new Error(i18n.t("chat.webHistoryTimeout") || "History request timed out"));
          }, HISTORY_TIMEOUT_MS);
        }
      : undefined;
    const entry: PendingReq = {
      cmd,
      handedOff: false,
      exportChunks: cmd === "load_all_session_messages" ? [] : undefined,
      acknowledge: windowed ? (received) => control("exportAck", received) : undefined,
      touch: cmd === "load_all_session_messages" ? armTimeout : undefined,
      resolve: resolve as (v: unknown) => void,
      reject,
    };
    this.pending.set(id, entry);
    signal?.addEventListener("abort", abort, { once: true });
    armTimeout?.();
    try {
      socket.send(JSON.stringify({ type: "invoke", id, cmd, args: args ?? {} }));
      entry.handedOff = true;
      return await promise;
    } catch (error) {
      control("exportCancel");
      throw error;
    } finally {
      signal?.removeEventListener("abort", abort);
      clearTimeout(timer);
      this.pending.delete(id);
    }
  }

  async listen(name: string, cb: Listener): Promise<UnlistenFn> {
    void this.ensure();
    let subs = this.listeners.get(name);
    if (!subs) {
      subs = new Set();
      this.listeners.set(name, subs);
    }
    subs.add(cb);
    return () => {
      const set = this.listeners.get(name);
      if (!set) return;
      set.delete(cb);
      if (set.size === 0) this.listeners.delete(name);
    };
  }

  serverVersion(): Promise<string | null> {
    if (this.versionValue !== null) return Promise.resolve(this.versionValue);
    const { promise, resolve } = Promise.withResolvers<string | null>();
    this.versionWaiters.push(resolve);
    void this.ensure();
    return promise;
  }
}

let bridge: WebBridge | null = null;
const historyCache = new RemoteHistoryCache();

/** Drop-in for @tauri-apps/api/core invoke. */
export function invoke<T>(cmd: string, args?: Record<string, unknown>, signal?: AbortSignal): Promise<T> {
  if (!isWeb) return tauriInvoke<T>(cmd, args);
  const connection = bridge ??= new WebBridge();
  return historyCache.request<T>(cmd, args, (command, parameters) => connection.invoke(command, parameters, signal));
}

/** Drop-in for @tauri-apps/api/event listen (same payload-wrapped shape). */
export function listen<T>(
  name: string,
  cb: (e: { payload: T }) => void,
): Promise<UnlistenFn> {
  if (!isWeb) return tauriListen<T>(name, cb);
  return (bridge ??= new WebBridge()).listen(name, (payload) => cb({ payload: payload as T }));
}

/** Version reported by the bridge hello frame; null when unavailable. */
export function serverVersion(): Promise<string | null> {
  if (!isWeb) return Promise.resolve(null);
  return (bridge ??= new WebBridge()).serverVersion();
}
