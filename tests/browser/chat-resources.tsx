import { createRoot } from "react-dom/client";
import type { Message } from "@/lib/ipc";
import { buildBotBlock } from "@/features/chat/components/agent-block";
import { MessageTimeline } from "@/features/chat/components/MessageTimeline";
import { useChatStore } from "@/features/chat/store";
import { handleEngineEvents } from "@/features/chat/store/engine-events";
import { EMPTY_SESSION, runRouting } from "@/features/chat/store/stream";

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
const noop = () => {};

function timeline(index: number) {
  const badge = index === 3 ? "" : buildBotBlock({ name: "Bot", botId: "demo", body: "test" });
  const messages: Message[] = [];
  for (let i = 0; i < 6; i++) {
    messages.push(
      { seq: i * 2, role: "user", text: "问题 " + i + badge, ts: null },
      { seq: i * 2 + 1, role: "assistant", text: "回答 **" + i + "** 🙂", ts: null },
    );
  }
  return { ...EMPTY_SESSION, messages };
}

// Allocate independent, flat strings. Shared strings or lazy concatenation
// would measure retained references without exercising comparable JS heaps.
function tool(byte: number): Message {
  const result = new TextDecoder().decode(new Uint8Array(1_100_000).fill(byte));
  return { seq: 1, role: "tool", text: "Read", ts: null, result };
}

function closeRunningTabs() {
  const openTabs = Array.from({ length: 10 }, (_, i) => ({
    engine: "codex", workspacePath: "", sessionId: String(i),
  }));
  useChatStore.setState({
    active: null, openTabs,
    bySession: Object.fromEntries(openTabs.map(({ sessionId }, i) => {
      runRouting.set("run-" + i, "codex/" + sessionId);
      return ["codex/" + sessionId, {
        ...EMPTY_SESSION, streaming: true, messages: [tool(65 + i)], subagentHistory: [tool(97 + i)],
      }];
    })),
    streamingByKey: Object.fromEntries(openTabs.map(({ sessionId }) => ["codex/" + sessionId, true])),
  });
  for (const tab of openTabs) useChatStore.getState().closeTab(tab.engine, tab.sessionId, tab.workspacePath);
  const running = Object.keys(useChatStore.getState().bySession).length;
  handleEngineEvents(openTabs.map(({ engine, sessionId }, i) => ({
    kind: "done", engine, sessionId, runId: "run-" + i, seq: 2, data: { usage: null },
  })), {
    set: useChatStore.setState, get: useChatStore.getState,
    drainQueue: noop, markUnseenIfBackground: noop, upsertSessionMeta: noop,
  });
  return running;
}

export async function runResources(output: HTMLOutputElement) {
  const host = document.getElementById("fixture")!;
  const root = createRoot(host);
  const sessions = [0, 1, 2, 3].map(timeline);
  const show = (active: number) => root.render(
    <div style={{ position: "relative", width: "100%" }}>
      {sessions.map((session, i) => (
        <div key={i} style={{ position: "absolute", inset: 0, display: "flex", flexDirection: "column",
          visibility: i === active ? "visible" : "hidden" }}>
          <MessageTimeline session={session} visible={i === active} streaming={false}
            workspacePath="" onLoadEarlier={noop} />
        </div>
      ))}
    </div>,
  );
  // In manual mode a profiler can sample a steady phase without a polling loop.
  const step = new URLSearchParams(location.search).has("step");
  async function phase(name: string, ms: number) {
    output.textContent = name;
    output.dataset.phase = name;
    if (!step) return wait(ms);
    const button = document.createElement("button");
    button.textContent = "Next";
    output.append(button);
    await new Promise<void>(resolve => { button.onclick = () => resolve(); });
    button.remove();
  }

  let draws = 0;
  const clear = CanvasRenderingContext2D.prototype.clearRect;
  CanvasRenderingContext2D.prototype.clearRect = function (...args) {
    if (this.canvas.closest('[data-avatar-type="generated"]')) draws++;
    clear.apply(this, args);
  };
  let activeDraws, idleDraws, idleMs, resumedDraws, canvases;
  try {
    show(0);
    await wait(800);
    draws = 0;
    await wait(350);
    activeDraws = draws;
    show(3);
    await wait(400);
    canvases = host.querySelectorAll('[data-avatar-type="generated"] canvas').length;
    draws = 0;
    const start = performance.now();
    await phase("idle", 2000);
    idleMs = Math.round(performance.now() - start);
    idleDraws = draws;
    show(0);
    await wait(400);
    draws = 0;
    await wait(350);
    resumedDraws = draws;
  } finally {
    root.unmount();
    CanvasRenderingContext2D.prototype.clearRect = clear;
  }
  await wait(200);
  await phase("empty", 200);
  const running = closeRunningTabs();
  await wait(200);
  const state = useChatStore.getState();
  const retained = Object.keys(state.bySession).filter(key => {
    const { messages, subagentHistory } = state.bySession[key];
    return messages.length || subagentHistory.length;
  });
  const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const passed = canvases === 18 && idleDraws === 0
    && (reduced ? activeDraws === 0 && resumedDraws === 0 : activeDraws > 0 && resumedDraws > 0)
    && running === 10 && !state.openTabs.length && !runRouting.size && !Object.keys(state.streamingByKey).length
    && retained.join() === "codex/7,codex/8,codex/9"
    && retained.every(key => {
      const session = state.bySession[key];
      return !session.streaming && session.messages.length === 1 && session.subagentHistory.length === 1;
    });
  output.textContent = JSON.stringify({
    status: passed ? "PASS" : "FAIL", reduced, canvases, activeDraws, idleDraws, idleMs, resumedDraws, running, retained,
  });
  output.dataset.phase = "done";
}
