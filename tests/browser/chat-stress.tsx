import { useLayoutEffect } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "@/lib/i18n";
import type { Message } from "@/lib/ipc";
import { MessageTimeline } from "@/features/chat/components/MessageTimeline";
import { useChatStore } from "@/features/chat/store";
import { handleEngineEvents, type EngineEventDeps } from "@/features/chat/store/engine-events";
import { EMPTY_SESSION, runRouting } from "@/features/chat/store/stream";

// A standalone browser replay. Ten independent arrays share immutable history.
// Only the foreground timeline mounts. No CLI, native session index or model.
const deps: EngineEventDeps = {
  set: useChatStore.setState,
  get: useChatStore.getState,
  drainQueue: () => {},
  markUnseenIfBackground: () => {},
  upsertSessionMeta: () => {},
};
const history = Array.from({ length: 99_998 }, (_, i): Message => {
  const seq = i + 1;
  if (i % 10 === 1) return { seq, role: "tool", text: "Read", ts: null, result: "ok" };
  return i % 10 === 0 || i % 10 === 4
    ? { seq, role: "user", text: i % 20 === 0 ? "继续" : `问题 ${seq}`, ts: null }
    : { seq, role: "assistant", text: `回答 ${seq} 🙂`, ts: null };
});
const streams = Array.from({ length: 10 }, (_, i) => ({
  engine: "codex", sessionId: String(i), runId: `run-${i}`,
}));
const key = (i: number) => `codex/${i}`;
// Both modes use the same parser and visible text. The control also checks markup.
const formatted = new URLSearchParams(location.search).has("formatted");
const initial = (i: number) => formatted ? `**会话 ${i}** 🙂` : `会话 ${i} 🙂`;
const interval = 20;
const packets = Array.from({ length: 150 }, (_, n) => streams.map((stream, i) => ({
  ...stream, seq: n + 1, kind: "delta" as const,
  // Ten synthetic units per packet, distinguishable across streams and batches.
  data: Array.from({ length: 10 }, (_, j) => ` ${i}字${10 * n + j}`).join(""),
})));
const expected = streams.map((_, i) => initial(i) + packets.map(batch => batch[i].data).join(""));
const expectedDom = formatted ? expected[0].replace("**会话 0**", "会话 0") : expected[0];
const markupLength = expected[0].length - expectedDom.length;
let offset = initial(0).length;
const ends = packets.map(batch => (offset += batch[0].data.length));
useChatStore.setState({
  active: { engine: "codex", sessionId: "0", workspacePath: "" },
  bySession: Object.fromEntries(streams.map(({ runId }, i) => {
    runRouting.set(runId, key(i));
    const messages = history.slice();
    messages.push(
      { seq: 99_999, role: "user", text: "继续", ts: null },
      { seq: 100_000, role: "assistant", text: initial(i), ts: null, live: true },
    );
    return [key(i), { ...EMPTY_SESSION, messages, streaming: true, turnStartedAt: Date.now() }];
  })),
  streamingByKey: Object.fromEntries(streams.map((_, i) => [key(i), true])),
});

const frames: number[] = [];
const commits: number[] = [];
const delays: number[] = [];
const domDelays: number[] = [];
const output = document.querySelector("output")!;
const frame = () => new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
let start = 0;
let sent = 0;
let updatedAt = 0;
let raf = 0;
const unsubscribe = useChatStore.subscribe((state, prev) => {
  if (state.bySession[key(0)].messages !== prev.bySession[key(0)].messages) updatedAt = performance.now();
});

function recordPackets(samples: number[], length: number, now: number) {
  // Coalesced packets share an observation time but have distinct deadlines.
  while (samples.length < sent && ends[samples.length] <= length) {
    samples.push(now - (start + samples.length * interval));
  }
}

function Replay() {
  const session = useChatStore(s => s.bySession[key(0)]);
  useLayoutEffect(() => {
    if (!start || !session.streaming) return;
    const now = performance.now();
    commits.push(now - updatedAt);
    recordPackets(delays, session.messages.at(-1)!.text.length, now);
  }, [session.messages, session.streaming]);
  return <MessageTimeline session={session} streaming={session.streaming} workspacePath="" onLoadEarlier={() => {}} />;
}

function p95(samples: number[]) {
  const sorted = samples.slice().sort((a, b) => a - b);
  return sorted.length ? Number(sorted[Math.ceil(sorted.length * 0.95) - 1].toFixed(2)) : null;
}

async function run() {
  createRoot(document.getElementById("fixture")!).render(<Replay />);
  for (let i = 0; i < 10; i++) await frame();
  output.textContent = "Running…";
  start = performance.now();
  let last = start;
  let maxLength = 0;
  let prefixIntact = true;
  const rendered = () => document.querySelector('[data-index="99999"] .prose-chat')?.textContent;
  function observe() {
    const now = performance.now();
    frames.push(now - last);
    last = now;
    const text = rendered();
    if (text != null) {
      if (text.length < maxLength || !expectedDom.startsWith(text)) prefixIntact = false;
      maxLength = Math.max(maxLength, text.length);
      recordPackets(domDelays, text.length + markupLength, now);
    }
    raf = requestAnimationFrame(observe);
  }
  raf = requestAnimationFrame(observe);
  while (sent < packets.length) {
    const wait = start + sent * interval - performance.now();
    if (wait > 0) await new Promise(resolve => setTimeout(resolve, wait));
    else handleEngineEvents(packets[sent++], deps);
  }
  await frame();
  await frame();
  const elapsedMs = Math.round(performance.now() - start);
  const streamFrames = frames.slice();
  handleEngineEvents(streams.map(stream => ({
    ...stream, seq: packets.length + 1, kind: "done" as const, data: {},
  })), deps);
  const complete = streams.every(({ runId }, i) => {
    const session = deps.get().bySession[key(i)];
    const tail = session.messages.at(-1)!;
    return !session.streaming && !tail.live && !runRouting.has(runId) &&
      session.messages.length === 100_000 && tail.text === expected[i];
  });
  const until = performance.now() + 3_000;
  while (domDelays.length < packets.length && performance.now() < until) await frame();
  await frame();
  const viewport = document.querySelector("[data-virtual-inner]")!.parentElement!;
  const gap = Math.max(0, viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop);
  const strong = document.querySelector('[data-index="99999"] .prose-chat strong');
  const visible = rendered() === expectedDom && domDelays.length === packets.length && gap <= 1 &&
    (!formatted || strong?.textContent === "会话 0");
  output.textContent = JSON.stringify({
    status: complete && visible && prefixIntact && delays.length === packets.length ? "PASS" : "FAIL",
    formatted, complete, visible, prefixIntact, gap, elapsedMs, packets: delays.length, commits: commits.length,
    storeToLayoutP95Ms: p95(commits), scheduledToLayoutP95Ms: p95(delays),
    scheduledToDomP95Ms: p95(domDelays),
    frameGapP95Ms: p95(streamFrames), framesOver50Ms: streamFrames.filter(gap => gap > 50).length,
  });
}

void run().catch(error => {
  output.textContent = JSON.stringify({ status: "ERROR", error: String(error) });
}).finally(() => {
  cancelAnimationFrame(raf);
  unsubscribe();
});
