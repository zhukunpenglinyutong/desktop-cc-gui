import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  prepare: vi.fn(async () => ({
    provider: "qwen" as const,
    model: "qwen3.8-omni-flash-realtime",
    browserConfig: {
      modalities: ["text", "audio"],
      turn_detection: { type: "semantic_vad" },
    },
  })),
  createSession: vi.fn(async () => ({
    answer: "v=0\r\nanswer",
    provider: "qwen" as const,
    model: "qwen3.8-omni-flash-realtime",
  })),
  stop: vi.fn(async () => {}),
  channels: [] as FakeChannel[],
  audios: [] as FakeAudio[],
  connections: [] as FakeRTCPeerConnection[],
  getUserMedia: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    voiceChatPrepare: mocks.prepare,
    voiceChatCreateSession: mocks.createSession,
    voiceChatStop: mocks.stop,
  },
}));

class FakeChannel {
  label: string;
  readyState = "open";
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;
  readonly sent: Array<Record<string, unknown>> = [];

  constructor(label: string) {
    this.label = label;
  }

  send(payload: string) {
    const message = JSON.parse(payload) as Record<string, unknown>;
    this.sent.push(message);
    if (message.type === "session.update") {
      queueMicrotask(() =>
        this.emit({ type: "session.updated", event_id: "session-updated" }),
      );
    }
  }

  emit(event: Record<string, unknown>) {
    this.onmessage?.({ data: JSON.stringify(event) });
  }

  close() {}
}

class FakeAudio {
  autoplay = false;
  muted = false;
  srcObject: unknown = null;
  play = vi.fn(async () => {});
  pause = vi.fn();

  constructor() {
    mocks.audios.push(this);
  }
}

class FakeRTCPeerConnection {
  iceGatheringState = "complete";
  connectionState = "connected";
  localDescription: { type: string; sdp: string } | null = null;
  ontrack: ((event: { streams: unknown[]; track: unknown }) => void) | null = null;
  ondatachannel: (() => void) | null = null;
  onconnectionstatechange: (() => void) | null = null;
  readonly transceiverDirections: string[] = [];
  channel: FakeChannel | null = null;

  constructor() {
    mocks.connections.push(this);
  }

  addTransceiver(_kind: string, init?: { direction?: string }) {
    this.transceiverDirections.push(init?.direction ?? "sendrecv");
    return {};
  }

  createDataChannel(label: string) {
    this.channel = new FakeChannel(label);
    mocks.channels.push(this.channel);
    return this.channel;
  }

  async createOffer() {
    return { type: "offer", sdp: "v=0\r\noffer" };
  }

  async setLocalDescription(description: { type: string; sdp: string }) {
    this.localDescription = description;
  }

  async setRemoteDescription() {
    this.ontrack?.({ streams: [{}], track: {} });
    queueMicrotask(() =>
      this.channel?.emit({ type: "session.created", event_id: "session-created" }),
    );
  }

  close() {}
}

const { VoiceChatSession } = await import("./voice-chat-session");

function createCallbacks() {
  return {
    onPhase: vi.fn(),
    onError: vi.fn(),
  };
}

describe("VoiceChatSession", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.channels.length = 0;
    mocks.audios.length = 0;
    mocks.connections.length = 0;
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: mocks.getUserMedia },
    });
    Object.defineProperty(window, "Audio", {
      configurable: true,
      value: FakeAudio,
    });
    Object.defineProperty(window, "RTCPeerConnection", {
      configurable: true,
      value: FakeRTCPeerConnection,
    });
  });

  it("is a receive-only narrator that never requests microphone audio", async () => {
    const callbacks = createCallbacks();
    const session = new VoiceChatSession(callbacks);
    await session.start();

    expect(mocks.getUserMedia).not.toHaveBeenCalled();
    expect(mocks.connections[0].transceiverDirections).toEqual(["recvonly"]);
    expect(callbacks.onPhase).toHaveBeenLastCalledWith("listening");

    const channel = mocks.channels[0];
    const audio = mocks.audios[0];
    expect(audio.muted).toBe(true);

    session.enqueueNarration("CC GUI 正在处理这个请求。");
    expect(audio.muted).toBe(true);
    expect(channel.sent).toContainEqual(
      expect.objectContaining({
        type: "conversation.item.create",
        item: expect.objectContaining({
          role: "user",
          content: [
            expect.objectContaining({
              text: "HOST_NARRATION: CC GUI 正在处理这个请求。",
            }),
          ],
        }),
      }),
    );
    expect(channel.sent.some((message) => message.type === "response.create")).toBe(
      true,
    );

    channel.emit({
      type: "response.created",
      event_id: "response-created",
      response_id: "response-1",
    });
    expect(audio.muted).toBe(false);
    expect(callbacks.onPhase).toHaveBeenLastCalledWith("narrating");

    session.interrupt();
    expect(audio.muted).toBe(true);
    expect(channel.sent.some((message) => message.type === "response.cancel")).toBe(
      true,
    );
    expect(callbacks.onPhase).toHaveBeenLastCalledWith("listening");
    await session.stop();
  });

  it("cancels and keeps muted any response the host did not request", async () => {
    const callbacks = createCallbacks();
    const session = new VoiceChatSession(callbacks);
    await session.start();
    const channel = mocks.channels[0];

    channel.emit({
      type: "response.created",
      event_id: "auto-response",
      response_id: "auto-1",
    });

    expect(mocks.audios[0].muted).toBe(true);
    expect(channel.sent.some((message) => message.type === "response.cancel")).toBe(
      true,
    );
    expect(callbacks.onPhase).not.toHaveBeenCalledWith("narrating");
    await session.stop();
  });
});
