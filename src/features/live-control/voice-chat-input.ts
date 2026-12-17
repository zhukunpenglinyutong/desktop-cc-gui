import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { ipc } from "@/lib/ipc";
import { pcm16Base64, TARGET_SAMPLE_RATE } from "./pcm-audio";

export interface ContinuousVoiceInputCallbacks {
  onSpeechStarted: () => void;
  onSpeechStopped: () => void;
  onTranscript: (text: string) => void;
  onError: (message: string) => void;
}

interface AsrEvent {
  type?: string;
  transcript?: string;
  error?: { message?: string };
}

const LIVE_CONTROL_ASR_EVENT = "livecontrol://asr-event";

/**
 * Dedicated microphone transport for realtime chat.
 *
 * Qwen ASR Realtime runs in continuous server-VAD mode and forwards only final
 * user transcripts to the normal CC GUI Turn stream. The Omni narrator never
 * receives microphone audio.
 */
export class ContinuousVoiceInput {
  private microphone: MediaStream | null = null;
  private audioContext: AudioContext | null = null;
  private sourceNode: MediaStreamAudioSourceNode | null = null;
  private processorNode: ScriptProcessorNode | null = null;
  private silentGain: GainNode | null = null;
  private unlisten: UnlistenFn | null = null;
  private readyPromise: Promise<void> | null = null;
  private resolveReady: (() => void) | null = null;
  private rejectReady: ((error: Error) => void) | null = null;
  private audioSendChain: Promise<void> = Promise.resolve();
  private sessionReady = false;
  private stopped = false;

  constructor(private readonly callbacks: ContinuousVoiceInputCallbacks) {}

  async start(): Promise<void> {
    this.stopped = false;
    this.sessionReady = false;
    try {
      const AudioContextConstructor =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      if (!AudioContextConstructor) throw new Error("Web Audio is not available.");

      await ipc.liveVoicePrepare();
      this.microphone = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
          channelCount: 1,
        },
        video: false,
      });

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

      this.sourceNode = context.createMediaStreamSource(this.microphone);
      this.processorNode = context.createScriptProcessor(2048, 1, 1);
      this.silentGain = context.createGain();
      this.silentGain.gain.value = 0;
      this.processorNode.onaudioprocess = (event) => {
        if (this.stopped || !this.sessionReady) return;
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

      this.unlisten = await listen<AsrEvent>(LIVE_CONTROL_ASR_EVENT, (event) => {
        this.handleAsrEvent(event.payload);
      });
      await this.openAsrSession();
    } catch (error) {
      this.fail(error instanceof Error ? error.message : String(error));
      throw error;
    }
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    this.cancelReady(new Error("Realtime voice input stopped."));
    this.cleanupAudio();
    await ipc.liveVoiceAsrStop().catch(() => {});
  }

  private fail(message: string): void {
    if (this.stopped) return;
    this.stopped = true;
    this.cancelReady(new Error(message));
    this.cleanupAudio();
    void ipc.liveVoiceAsrStop().catch(() => {});
    this.callbacks.onError(message);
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
    if (this.stopped) return;
    this.sessionReady = false;
    this.readyPromise = new Promise<void>((resolve, reject) => {
      this.resolveReady = resolve;
      this.rejectReady = reject;
    });
    try {
      await ipc.liveVoiceAsrStartContinuous();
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
        this.readyPromise = null;
        console.info("[live-control] Qwen ASR session ready (continuous server VAD)");
        break;
      case "input_audio_buffer.speech_started":
        this.callbacks.onSpeechStarted();
        break;
      case "input_audio_buffer.speech_stopped":
        this.callbacks.onSpeechStopped();
        break;
      case "conversation.item.input_audio_transcription.completed":
        if (event.transcript?.trim()) {
          this.callbacks.onTranscript(event.transcript.trim());
        }
        break;
      case "conversation.item.input_audio_transcription.failed":
        this.callbacks.onError(
          event.error?.message || "Qwen could not transcribe this utterance.",
        );
        break;
      case "livecontrol.closed":
        this.fail("The Qwen continuous ASR connection closed.");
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
}
