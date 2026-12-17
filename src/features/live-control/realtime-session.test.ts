import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  listener: null as ((event: { payload: Record<string, unknown> }) => void) | null,
  prepare: vi.fn(async () => ({ provider: "qwen", model: "qwen3-asr-realtime" })),
  asrStart: vi.fn(),
  asrAudio: vi.fn(async (_audio: string) => {}),
  asrFinish: vi.fn(async () => {}),
  asrStop: vi.fn(async () => {}),
  stop: vi.fn(async () => {}),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (_event: string, listener: typeof mocks.listener) => {
    mocks.listener = listener;
    return () => {};
  }),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    liveVoicePrepare: mocks.prepare,
    liveVoiceAsrStart: mocks.asrStart,
    liveVoiceAsrAudio: mocks.asrAudio,
    liveVoiceAsrFinish: mocks.asrFinish,
    liveVoiceAsrStop: mocks.asrStop,
    liveVoiceStop: mocks.stop,
  },
}));

const { LiveControlRealtimeSession } = await import("./realtime-session");

const audioState: {
  processor: ScriptProcessorNode | null;
  track: { enabled: boolean; stop: ReturnType<typeof vi.fn> } | null;
} = { processor: null, track: null };

class FakeAudioContext {
  readonly sampleRate = 16000;
  readonly state = "running";
  readonly destination = {};

  createMediaStreamSource() {
    return { connect: vi.fn(), disconnect: vi.fn() };
  }

  createScriptProcessor() {
    const processor = {
      onaudioprocess: null as ((event: unknown) => void) | null,
      connect: vi.fn(),
      disconnect: vi.fn(),
    };
    audioState.processor = processor as unknown as ScriptProcessorNode;
    return processor;
  }

  createGain() {
    return {
      gain: { value: 1 },
      connect: vi.fn(),
      disconnect: vi.fn(),
    };
  }

  async resume() {}
  async close() {}
}

function emitAsr(payload: Record<string, unknown>) {
  mocks.listener?.({ payload });
}

function harness() {
  const callbacks = {
    onPhase: vi.fn(),
    onPartialTranscript: vi.fn(),
    onFinalTranscript: vi.fn(),
    onError: vi.fn(),
  };
  return { callbacks, session: new LiveControlRealtimeSession(callbacks) };
}

describe("live-control Qwen ASR Manual transport", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.listener = null;
    audioState.processor = null;
    audioState.track = { enabled: false, stop: vi.fn() };
    mocks.asrStart.mockImplementation(async () => {
      queueMicrotask(() => emitAsr({ type: "session.updated" }));
    });
    const stream = {
      getAudioTracks: () => [audioState.track],
      getTracks: () => [audioState.track],
    } as unknown as MediaStream;
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn(async () => stream) },
    });
    Object.defineProperty(window, "AudioContext", {
      configurable: true,
      value: FakeAudioContext,
    });
  });

  it("uploads PCM only while talking, then commits on release", async () => {
    const { callbacks, session } = harness();
    await session.start();
    expect(callbacks.onPhase).toHaveBeenLastCalledWith("ready");
    expect(audioState.track?.enabled).toBe(false);

    const processor = audioState.processor as unknown as {
      onaudioprocess: ((event: unknown) => void) | null;
    };
    const frame = {
      inputBuffer: { getChannelData: () => new Float32Array([0, 0.25, -0.25, 0]) },
    };
    processor.onaudioprocess?.(frame);
    expect(mocks.asrAudio).not.toHaveBeenCalled();

    await session.setTalkActive(true);
    expect(audioState.track?.enabled).toBe(true);
    expect(callbacks.onPhase).toHaveBeenLastCalledWith("listening");
    processor.onaudioprocess?.(frame);
    await vi.waitFor(() => expect(mocks.asrAudio).toHaveBeenCalledTimes(1));
    expect(String(mocks.asrAudio.mock.calls[0][0]).length).toBeGreaterThan(4);

    await session.setTalkActive(false);
    expect(audioState.track?.enabled).toBe(false);
    expect(mocks.asrFinish).toHaveBeenCalledTimes(1);
    await session.stop();
  });

  it("emits streaming partial text and replaces it with the final transcript", async () => {
    const { callbacks, session } = harness();
    await session.start();

    emitAsr({
      type: "conversation.item.input_audio_transcription.text",
      text: "把当前屏幕",
      stash: "截图保存",
    });
    expect(callbacks.onPartialTranscript).toHaveBeenCalledWith(
      "把当前屏幕截图保存",
    );

    emitAsr({
      type: "conversation.item.input_audio_transcription.completed",
      transcript: "把当前屏幕截图保存到 screenshots 文件夹",
    });
    expect(callbacks.onFinalTranscript).toHaveBeenCalledWith(
      "把当前屏幕截图保存到 screenshots 文件夹",
    );
    await session.stop();
  });

  it("finishes the one-shot session and prepares the next session", async () => {
    const { session } = harness();
    await session.start();
    expect(mocks.asrStart).toHaveBeenCalledTimes(1);

    emitAsr({ type: "session.finished" });
    await vi.waitFor(() => expect(mocks.asrStart).toHaveBeenCalledTimes(2));
    expect(mocks.asrStop).toHaveBeenCalled();
    await session.stop();
  });
});
