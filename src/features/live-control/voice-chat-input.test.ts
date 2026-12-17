import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  listener: null as ((event: { payload: Record<string, unknown> }) => void) | null,
  prepare: vi.fn(async () => ({ provider: "qwen", model: "qwen3-asr-flash-realtime" })),
  startContinuous: vi.fn(async () => {}),
  audio: vi.fn(async (_audio: string) => {}),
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
    liveVoiceAsrStartContinuous: mocks.startContinuous,
    liveVoiceAsrAudio: mocks.audio,
    liveVoiceAsrStop: mocks.stop,
  },
}));

const { ContinuousVoiceInput } = await import("./voice-chat-input");

const audioState: {
  processor: {
    onaudioprocess: ((event: unknown) => void) | null;
  } | null;
  track: { stop: ReturnType<typeof vi.fn> } | null;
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
    audioState.processor = processor;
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

describe("ContinuousVoiceInput", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.listener = null;
    audioState.processor = null;
    audioState.track = { stop: vi.fn() };
    mocks.startContinuous.mockImplementation(async () => {
      queueMicrotask(() => emitAsr({ type: "session.updated" }));
    });
    const stream = {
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

  it("continuously uploads VAD input and forwards speech boundaries and final transcripts", async () => {
    const callbacks = {
      onSpeechStarted: vi.fn(),
      onSpeechStopped: vi.fn(),
      onTranscript: vi.fn(),
      onError: vi.fn(),
    };
    const input = new ContinuousVoiceInput(callbacks);
    await input.start();

    expect(mocks.startContinuous).toHaveBeenCalledTimes(1);
    audioState.processor?.onaudioprocess?.({
      inputBuffer: { getChannelData: () => new Float32Array([0, 0.25, -0.25, 0]) },
    });
    await vi.waitFor(() => expect(mocks.audio).toHaveBeenCalledTimes(1));

    emitAsr({ type: "input_audio_buffer.speech_started" });
    expect(callbacks.onSpeechStarted).toHaveBeenCalledTimes(1);
    emitAsr({ type: "input_audio_buffer.speech_stopped" });
    expect(callbacks.onSpeechStopped).toHaveBeenCalledTimes(1);

    emitAsr({
      type: "conversation.item.input_audio_transcription.completed",
      transcript: "今天北京天气怎么样",
    });
    expect(callbacks.onTranscript).toHaveBeenCalledWith("今天北京天气怎么样");

    await input.stop();
    expect(audioState.track?.stop).toHaveBeenCalled();
    expect(mocks.stop).toHaveBeenCalled();
  });
});
