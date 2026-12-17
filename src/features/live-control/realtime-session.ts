import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { ipc } from "@/lib/ipc";

export type LiveControlPhase =
  | "idle"
  | "connecting"
  | "ready"
  | "listening"
  | "thinking"
  | "acting"
  | "paused"
  | "stopped"
  | "error";

export interface LiveControlCallbacks {
  onPhase: (phase: LiveControlPhase) => void;
  onPartialTranscript: (text: string) => void;
  onFinalTranscript: (text: string) => void;
  onError: (message: string) => void;
}

interface AsrEvent {
  type?: string;
  text?: string;
  stash?: string;
  transcript?: string;
  error?: { message?: string };
}

const LIVE_CONTROL_ASR_EVENT = "livecontrol://asr-event";
const TARGET_SAMPLE_RATE = 16_000;

function resampleTo16k(input: Float32Array, inputRate: number): Float32Array {
  if (inputRate === TARGET_SAMPLE_RATE) return input;
  const ratio = inputRate / TARGET_SAMPLE_RATE;
  const length = Math.max(1, Math.round(input.length / ratio));
  const output = new Float32Array(length);
  for (let i = 0; i < length; i += 1) {
    const position = i * ratio;
    const index = Math.floor(position);
    const next = Math.min(index + 1, input.length - 1);
    const fraction = position - index;
    output[i] = input[index] * (1 - fraction) + input[next] * fraction;
  }
  return output;
}

function pcm16Base64(input: Float32Array, inputRate: number): string {
  const samples = resampleTo16k(input, inputRate);
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    const sample = Math.max(-1, Math.min(1, samples[i]));
    const pcm = sample < 0 ? Math.round(sample * 0x8000) : Math.round(sample * 0x7fff);
    view.setInt16(i * 2, pcm, true);
  }
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 0x2000) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x2000));
  }
  return window.btoa(binary);
}

/**
 * Manual push-to-talk transport over the dedicated Qwen3 ASR Realtime API.
 *
 * No Omni model is involved, so there is no assistant response or output-token
 * charge. Audio is only uploaded while the button or Space is held. Releasing
 * commits the utterance, waits for its final transcript, and submits that text
 * to the active CC GUI conversation exactly like typed input.
 */
export class LiveControlRealtimeSession {
  private microphone: MediaStream | null = null;
  private audioContext: AudioContext | null = null;
  private sourceNode: MediaStreamAudioSourceNode | null = null;
  private processorNode: ScriptProcessorNode | null = null;
  private silentGain: GainNode | null = null;
  private unlisten: UnlistenFn | null = null;
  private readyPromise: Promise<void> | null = null;
  private resolveReady: (() => void) | null = null;
  private rejectReady: ((error: Error) => void) | null = null;
  private sessionReady = false;
  private audioSendChain: Promise<void> = Promise.resolve();
  private actionEpoch = 0;
  private stopped = false;
  private paused = false;
  private pttHeld = false;
  private completing = false;

  constructor(private readonly callbacks: LiveControlCallbacks) {}

  async start(): Promise<void> {
    this.stopped = false;
    this.paused = false;
    this.pttHeld = false;
    this.completing = false;
    this.callbacks.onPhase("connecting");

    try {
      const AudioContextConstructor =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      if (!AudioContextConstructor) throw new Error("Web Audio is not available.");
      let context: AudioContext;
      try {
        context = new AudioContextConstructor({ sampleRate: TARGET_SAMPLE_RATE });
      } catch {
        context = new AudioContextConstructor();
      }
      this.audioContext = context;
      if (context.state === "suspended") {
        await context.resume().catch(() => {});
      }

      this.unlisten = await listen<AsrEvent>(LIVE_CONTROL_ASR_EVENT, (event) => {
        this.handleAsrEvent(event.payload);
      });
      this.microphone = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
          channelCount: 1,
        },
        video: false,
      });
      for (const track of this.microphone.getAudioTracks()) track.enabled = false;

      this.sourceNode = context.createMediaStreamSource(this.microphone);
      this.processorNode = context.createScriptProcessor(2048, 1, 1);
      this.silentGain = context.createGain();
      this.silentGain.gain.value = 0;
      this.processorNode.onaudioprocess = (event) => {
        if (!this.pttHeld || this.stopped || this.paused) return;
        const samples = event.inputBuffer.getChannelData(0);
        const encoded = pcm16Base64(samples, context.sampleRate);
        this.audioSendChain = this.audioSendChain
          .then(() => ipc.liveVoiceAsrAudio(encoded))
          .catch((error: unknown) => {
            this.fail(error instanceof Error ? error.message : String(error));
          });
      };
      this.sourceNode.connect(this.processorNode);
      this.processorNode.connect(this.silentGain);
      this.silentGain.connect(context.destination);

      await ipc.liveVoicePrepare();
      await this.openAsrSession();
    } catch (error) {
      this.fail(error instanceof Error ? error.message : String(error));
      throw error;
    }
  }

  async setTalkActive(active: boolean): Promise<void> {
    if (this.stopped || this.paused || !this.microphone) return;
    if (active) {
      if (this.pttHeld) return;
      if (!this.sessionReady) {
        if (!this.readyPromise) return;
        await this.readyPromise;
      }
      if (this.stopped || this.paused || this.pttHeld) return;
      this.pttHeld = true;
      if (this.audioContext?.state === "suspended") {
        await this.audioContext.resume().catch(() => {});
      }
      for (const track of this.microphone.getAudioTracks()) track.enabled = true;
      this.callbacks.onPhase("listening");
      return;
    }

    if (!this.pttHeld) return;
    this.pttHeld = false;
    const epoch = this.actionEpoch;
    for (const track of this.microphone.getAudioTracks()) track.enabled = false;
    this.callbacks.onPhase("thinking");
    // Let the final captured frame reach the async invoke queue.
    await new Promise((resolve) => window.setTimeout(resolve, 80));
    await this.audioSendChain;
    if (this.stopped || this.paused || this.actionEpoch !== epoch) return;
    try {
      await ipc.liveVoiceAsrFinish();
      console.info("[live-control] ASR utterance committed");
    } catch (error) {
      this.fail(error instanceof Error ? error.message : String(error));
    }
  }

  async takeOver(): Promise<void> {
    if (this.stopped || this.paused) return;
    this.paused = true;
    this.pttHeld = false;
    this.actionEpoch += 1;
    for (const track of this.microphone?.getAudioTracks() ?? []) track.enabled = false;
    this.callbacks.onPhase("paused");
    await ipc.liveVoiceAsrStop().catch(() => {});
  }

  async resume(): Promise<void> {
    if (this.stopped || !this.paused) return;
    this.paused = false;
    this.callbacks.onPhase("connecting");
    try {
      await this.openAsrSession();
    } catch (error) {
      this.fail(error instanceof Error ? error.message : String(error));
      throw error;
    }
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    this.pttHeld = false;
    this.actionEpoch += 1;
    this.cancelReady(new Error("Live voice input stopped."));
    this.cleanupAudio();
    await Promise.all([
      ipc.liveVoiceAsrStop().catch(() => {}),
      ipc.liveVoiceStop().catch(() => {}),
    ]);
    this.callbacks.onPhase("stopped");
  }

  private fail(message: string): void {
    if (this.stopped) return;
    this.stopped = true;
    this.pttHeld = false;
    this.actionEpoch += 1;
    this.cancelReady(new Error(message));
    this.cleanupAudio();
    void ipc.liveVoiceAsrStop().catch(() => {});
    void ipc.liveVoiceStop().catch(() => {});
    this.callbacks.onError(message);
    this.callbacks.onPhase("error");
  }

  private cleanupAudio(): void {
    this.unlisten?.();
    this.unlisten = null;
    if (this.processorNode) {
      this.processorNode.onaudioprocess = null;
      this.processorNode.disconnect();
    }
    this.processorNode = null;
    this.sourceNode?.disconnect();
    this.sourceNode = null;
    this.silentGain?.disconnect();
    this.silentGain = null;
    if (this.audioContext) {
      void this.audioContext.close().catch(() => {});
    }
    this.audioContext = null;
    for (const track of this.microphone?.getTracks() ?? []) track.stop();
    this.microphone = null;
    this.sessionReady = false;
  }

  private cancelReady(error: Error): void {
    this.rejectReady?.(error);
    this.resolveReady = null;
    this.rejectReady = null;
    this.readyPromise = null;
  }

  private async openAsrSession(): Promise<void> {
    if (this.stopped || this.paused) return;
    this.sessionReady = false;
    this.readyPromise = new Promise<void>((resolve, reject) => {
      this.resolveReady = resolve;
      this.rejectReady = reject;
    });
    try {
      await ipc.liveVoiceAsrStart();
      await this.readyPromise;
    } catch (error) {
      this.sessionReady = false;
      await ipc.liveVoiceAsrStop().catch(() => {});
      throw error;
    }
  }

  private handleAsrEvent(event: AsrEvent): void {
    if (this.stopped) return;
    switch (event.type) {
      case "session.updated":
        this.sessionReady = true;
        this.resolveReady?.();
        this.resolveReady = null;
        this.rejectReady = null;
        this.callbacks.onPhase(this.pttHeld ? "listening" : "ready");
        console.info("[live-control] Qwen ASR session ready (Manual mode)");
        break;
      case "input_audio_buffer.committed":
        if (!this.paused) this.callbacks.onPhase("thinking");
        break;
      case "conversation.item.input_audio_transcription.text": {
        const partial = `${event.text ?? ""}${event.stash ?? ""}`.replace(/\s+$/, "");
        if (partial) this.callbacks.onPartialTranscript(partial);
        break;
      }
      case "conversation.item.input_audio_transcription.completed":
        if (event.transcript?.trim()) {
          this.callbacks.onFinalTranscript(event.transcript.trim());
        }
        break;
      case "conversation.item.input_audio_transcription.failed":
        this.callbacks.onError(
          event.error?.message || "Qwen could not transcribe this utterance.",
        );
        break;
      case "session.finished":
        this.handleSessionFinished();
        break;
      case "livecontrol.closed":
        if (!this.completing && !this.stopped && !this.paused) {
          this.cancelReady(new Error("Qwen ASR connection closed."));
          if (!this.sessionReady) {
            this.callbacks.onError("Qwen ASR connection closed.");
            this.callbacks.onPhase("error");
          }
        }
        break;
      case "error":
        this.callbacks.onError(
          event.error?.message ?? "The Qwen ASR session reported an error.",
        );
        break;
      default:
        break;
    }
  }

  private handleSessionFinished(): void {
    if (this.completing) return;
    this.completing = true;
    this.sessionReady = false;
    this.resolveReady = null;
    this.rejectReady = null;
    this.readyPromise = null;
    void ipc.liveVoiceAsrStop().catch(() => {});
    if (this.stopped || this.paused) return;
    this.callbacks.onPhase("connecting");
    void this.openAsrSession()
      .catch((error: unknown) => {
        this.callbacks.onError(error instanceof Error ? error.message : String(error));
        this.callbacks.onPhase("error");
      })
      .finally(() => {
        this.completing = false;
      });
  }

}
