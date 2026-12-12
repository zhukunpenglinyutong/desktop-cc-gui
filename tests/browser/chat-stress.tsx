import { useLayoutEffect } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "@/lib/i18n";
import type { Message } from "@/lib/ipc";
import { MessageTimeline } from "@/features/chat/components/MessageTimeline";
import { useChatStore } from "@/features/chat/store";
import { handleEngineEvents, type EngineEventDeps } from "@/features/chat/store/engine-events";
import { EMPTY_SESSION, runRouting } from "@/features/chat/store/stream";
import { startNativeSample } from "./chat-stress-native";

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
const params = new URLSearchParams(location.search);
const native = params.has("native");
let sample: ReturnType<typeof startNativeSample> | undefined;
const rich = params.has("rich");
// The formatted control preserves the default visible text.
const formatted = !rich && params.has("formatted");
const initial = (i: number) => formatted ? `**会话 ${i}** 🙂` : `会话 ${i} 🙂`;
const interval = 20;
const packetCount = 150;
const packetsPerBlock = 5;

// Deliberately split the table and fenced code across packets. Only the
// final packet can produce the unique, fully revealed bold checkpoint.
function richBlock(session: number, block: number) {
  const id = `${session}-${block + 1}`;
  const intro = `正在核对第 ${id} 批数据，中文、组合字符 e\u0301 和 emoji 👩‍💻 都应完整保留。以下为处理结果和对应的示例代码。`;
  const code = `const batch = "${id}";\nconsole.log(batch);\n`;
  const marker = `第 ${id} 批校验完成 ✅`;
  const fragments = [
    `\n\n${intro}\n\n| 批次 | 状态 |\n`,
    `| --- | --- |\n| ${id} | 已完成 |\n\n`,
    `\`\`\`ts\nconst batch = "${id}";\n`,
    "console.log(batch);\n```\n\n",
    `**${marker}**`,
  ];
  return { id, intro, code, marker, fragments };
}
const blocks = rich ? streams.map((_, i) =>
  Array.from({ length: packetCount / packetsPerBlock }, (_, block) => richBlock(i, block)),
) : null;
const packets = Array.from({ length: packetCount }, (_, n) => streams.map((stream, i) => ({
  ...stream, seq: n + 1, kind: "delta" as const,
  data: blocks
    ? blocks[i][Math.floor(n / packetsPerBlock)].fragments[n % packetsPerBlock]
    : Array.from({ length: 10 }, (_, j) => ` ${i}字${10 * n + j}`).join(""),
})));
const expected = streams.map((_, i) => initial(i) + packets.map(batch => batch[i].data).join(""));
const expectedDom = formatted ? expected[0].replace("**会话 0**", "会话 0") : expected[0];
const markupLength = expected[0].length - expectedDom.length;
let offset = initial(0).length;
const ends = packets.map(batch => (offset += batch[0].data.length));
const domSampleCount = blocks ? blocks[0].length : packets.length;

// Only inspect the entire rich document once, after settlement. Skip the
// code card's language label and copy control when checking the source.
function matchesRichDocument(root: Element, expectedBlocks: ReturnType<typeof richBlock>[]) {
  const children = root.children;
  if (children.length !== 1 + expectedBlocks.length * 4 || children[0].textContent !== initial(0)) return false;
  return expectedBlocks.every(({ id, intro, code, marker }, i) => {
    const offset = 1 + i * 4;
    const table = children[offset + 1];
    const cells = table.querySelectorAll("th, td");
    const end = children[offset + 3];
    return children[offset].textContent === intro && table.matches("table") &&
      cells.length === 4 && cells[0].textContent === "批次" && cells[1].textContent === "状态" &&
      cells[2].textContent === id && cells[3].textContent === "已完成" &&
      children[offset + 2].querySelector("pre code.language-ts")?.textContent === code &&
      end.textContent === marker && end.querySelector("strong")?.textContent === marker;
  });
}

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
  if (native) sample = startNativeSample();
  start = performance.now();
  let last = start;
  let maxLength = 0;
  let prefixIntact = true;
  const rendered = () => document.querySelector('[data-index="99999"] .prose-chat');
  function observe() {
    const now = performance.now();
    frames.push(now - last);
    last = now;
    const root = rendered();
    if (root && blocks) {
      // An unfinished table or fence may legitimately change shape. Track
      // only the last completed checkpoint and the next ones becoming visible.
      const markers = root.getElementsByTagName("strong");
      const shown = (i: number) => markers[i]?.textContent === blocks[0][i].marker;
      if (domDelays.length && !shown(domDelays.length - 1)) prefixIntact = false;
      while ((domDelays.length + 1) * packetsPerBlock <= sent && shown(domDelays.length)) {
        const closingPacket = (domDelays.length + 1) * packetsPerBlock - 1;
        domDelays.push(now - (start + closingPacket * interval));
      }
    } else if (root) {
      const text = root.textContent!;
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
  while (domDelays.length < domSampleCount && performance.now() < until) await frame();
  await frame();
  const viewport = document.querySelector("[data-virtual-inner]")!.parentElement!;
  const gap = Math.max(0, viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop);
  const root = rendered();
  const visible = root !== null && domDelays.length === domSampleCount && gap <= 1 && (blocks
    ? matchesRichDocument(root, blocks[0])
    : root.textContent === expectedDom && (!formatted || root.querySelector("strong")?.textContent === "会话 0"));
  const metrics = sample?.read();
  const sampled = !metrics || (!metrics.hidden && metrics.resizeSamples > 1 &&
    metrics.maxResizeGap <= 1 && metrics.liveRenderCommits > 0);
  output.textContent = JSON.stringify({
    status: sampled && complete && visible && prefixIntact && delays.length === packets.length ? "PASS" : "FAIL",
    formatted, complete, visible, prefixIntact, gap, elapsedMs, packets: delays.length, commits: commits.length,
    ...(blocks && { rich, domBlocks: domDelays.length, packetsPerBlock }),
    storeToLayoutP95Ms: p95(commits), scheduledToLayoutP95Ms: p95(delays),
    scheduledToDomP95Ms: p95(domDelays),
    frameGapP95Ms: p95(streamFrames), framesOver50Ms: streamFrames.filter(gap => gap > 50).length,
    ...metrics,
  });
}

void run().catch(error => {
  output.textContent = JSON.stringify({ status: "ERROR", error: String(error) });
}).finally(() => {
  cancelAnimationFrame(raf);
  unsubscribe();
  sample?.dispose();
  if (native) document.title = "replay-end:" + output.textContent;
});
