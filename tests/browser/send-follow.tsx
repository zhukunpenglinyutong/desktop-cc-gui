// Real composer, queue, virtualized timeline and send path. No native session or model.
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import "../../src/index.css";
import i18n from "@/lib/i18n";
import { ipc, type Message } from "@/lib/ipc";
import { ChatConversation } from "@/features/chat/components/ChatConversation";
import { sessionKey, useChatStore as store } from "@/features/chat/store";
import { EMPTY_SESSION } from "@/features/chat/store/stream";
import { handleEngineEvents } from "@/features/chat/store/engine-events";
import { startShortcutRuntime } from "@/features/shortcuts/runtime";

const tab = { engine: "claude", sessionId: "fixture", workspacePath: "/fixture" };
const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
const scenario = new URLSearchParams(location.search).get("case") ?? "send";
const messages = Array.from({ length: scenario === "empty" ? 0 : 80 }, (_, i): Message => ({
  seq: i + 1, role: i % 2 ? "assistant" : "user", ts: null,
  text: i % 2 ? "Reply\n\n历史记录 🙂\n\nMore" : "Prompt " + i,
}));
if (scenario === "grant") {
  messages[69] = { seq: 70, role: "grant", grant: { status: "granted" }, path: "/fixture", ts: null, text: "Grant" };
}
const delayed = ["late", "tabs", "cancel"].includes(scenario);
const ack = Promise.withResolvers<void>();
const runs: string[] = [];
// Isolate the fixture from the desktop and web-access transports.
Object.assign(ipc, Object.fromEntries(Object.keys(ipc).map(name => [name, async () => []])), {
  gitStatus: async () => ({ staged: [], unstaged: [], untracked: [], branch: "demo" }),
  listBuiltInAgents: async () => ({ agents: [], divisions: [] }),
  getAppSettings: async () => ({}),
  sendMessage: async ({ runId }: { runId: string }) => {
    runs.push(runId);
    if (scenario === "reject") throw new Error("CCGUI_FOLLOWUP_CHANGED");
    if (delayed) await ack.promise;
    return { runId, sessionId: tab.sessionId };
  },
});
store.setState({
  active: tab, openTabs: [tab], activeEngine: tab.engine, sendShortcut: "enter",
  bySession: { [key]: { ...EMPTY_SESSION, messages } },
  refreshSessionUsage: async () => {},
});

const output = document.querySelector("output")!;
const frames = async (count = 8) => {
  for (let i = 0; i < count; i++) await new Promise(requestAnimationFrame);
};
function check(ok: boolean, reason: string) {
  if (!ok) throw new Error(reason);
}

async function run() {
  check([
    "send", "queue", "reject", "grant", "manual", "toc", "search", "prepend", "late", "tabs",
    "empty", "remote", "resumed", "compact", "cancel", "keyboard",
  ].includes(scenario), "unknown case");
  await i18n.changeLanguage("en");
  startShortcutRuntime();
  const root = createRoot(document.getElementById("fixture")!);
  const show = (active: typeof tab) => root.render(
    <MemoryRouter>
      <div style={{ height: 700, width: 900, display: "flex", flexDirection: "column" }}>
        <ChatConversation active={active} engines={[]} workspaces={[]} startNewChat={() => {}} composerInputRef={{ current: null }} />
      </div>
    </MemoryRouter>,
  );
  show(tab);
  await frames(20);
  const el = document.querySelector("[data-sentinel]")!.parentElement!;
  const input = document.querySelector<HTMLElement>("[contenteditable=true]")!;
  const gap = () => el.scrollHeight - el.clientHeight - el.scrollTop;
  const pinned = () => check(Math.abs(gap()) <= 1, "tail gap " + gap());
  const up = async () => {
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -900 }));
    el.scrollTop -= 900;
    await frames();
    check(gap() > 300, "failed to scroll into history");
    return el.scrollTop;
  };
  const send = async () => {
    input.focus();
    input.textContent = "Follow me";
    input.dispatchEvent(new InputEvent("input", { bubbles: true }));
    await frames(2);
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await frames();
  };
  const deps = {
    set: store.setState, get: store.getState, drainQueue: () => {},
    markUnseenIfBackground: () => {}, upsertSessionMeta: () => {},
  };
  const event = (runId: string, seq: number) => ({ runId, seq, engine: tab.engine, sessionId: tab.sessionId });
  const delta = async (seq: number, runId = runs.at(-1)!) => {
    handleEngineEvents([{
      ...event(runId, seq), kind: "delta", data: "**中文🙂**\n\n".repeat(scenario === "empty" ? 40 : 18),
    }], deps);
    await frames(20);
  };

  if (scenario === "search" || scenario === "prepend") {
    const mac = navigator.platform.includes("Mac");
    window.dispatchEvent(new KeyboardEvent("keydown", {
      key: "f", code: "KeyF", ctrlKey: !mac, metaKey: mac, cancelable: true,
    }));
    await frames();
    const find = document.querySelector<HTMLInputElement>('[role="search"] input')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
      find, scenario === "search" ? "Follow me" : "Prompt 40",
    );
    find.dispatchEvent(new Event("input", { bubbles: true }));
    await frames();
  }
  if (scenario === "toc") {
    document.querySelector<HTMLButtonElement>("nav button[aria-controls]")!.click();
    await frames();
    document.querySelectorAll<HTMLButtonElement>("nav li button")[4].click();
    await frames(75);
    check(gap() > 1000, "directory jump failed");
  } else if (scenario === "empty") {
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -900 }));
  } else {
    await up();
  }
  const before = el.scrollTop;
  if (scenario === "remote" || scenario === "resumed") {
    await delta(1, "remote");
    check(store.getState().bySession[key].streaming, "remote turn did not start");
    check(el.scrollTop === before, "remote turn interrupted reading");
    if (scenario === "resumed") {
      handleEngineEvents([{ ...event("remote", 2), kind: "done", data: { usage: null } }], deps);
      await frames();
      check(!store.getState().bySession[key].streaming, "turn did not settle");
      handleEngineEvents([{ ...event("remote", 3), kind: "turn_resumed", data: null }], deps);
      await delta(4, "remote");
      check(store.getState().bySession[key].streaming, "turn did not resume");
      check(el.scrollTop === before, "background continuation interrupted reading");
    }
    return;
  }
  if (scenario === "compact") {
    const compact = store.getState().compactContext(key, { trigger: "threshold" });
    await frames();
    check(runs.length === 1 && store.getState().bySession[key].streaming, "compaction did not start");
    check(el.scrollTop === before, "compaction interrupted reading");
    handleEngineEvents([{ ...event(runs[0], 1), kind: "done", data: { usage: null } }], deps);
    await compact;
    await store.getState().send(i18n.t("chat.autoCompactResume"), [], {}, tab);
    await delta(1);
    check(runs.length === 2, "missing automatic continuation");
    check(el.scrollTop === before, "hidden nudge interrupted reading");
    return;
  }
  if (scenario === "grant") {
    const resend = [...el.querySelectorAll("button")].find(b => b.textContent?.includes("Resend last message"))!;
    resend.click();
    await frames();
  } else {
    await send();
  }
  check(runs.length === 1, "expected one send");
  if (scenario === "reject") {
    check(store.getState().drafts[key] === "Follow me", "expected restored draft");
    check(el.scrollTop === before, "rejected send moved viewport");
    return;
  }
  if (delayed) check(el.scrollTop === before, "optimistic send interrupted reading");
  if (scenario === "cancel") {
    await store.getState().interrupt(tab);
    ack.resolve();
    await frames();
    check(store.getState().bySession[key].interrupted, "stop did not cancel the send");
    check(el.scrollTop === before, "cancelled send interrupted reading");
    return;
  }
  if (scenario === "late") {
    const paused = await up();
    ack.resolve();
    await frames();
    await delta(1);
    check(el.scrollTop === paused, "late acknowledgement overrode scrolling");
    return;
  }
  if (scenario === "tabs") {
    const other = { ...tab, sessionId: "other" };
    const otherKey = sessionKey(other.engine, other.sessionId, other.workspacePath);
    store.setState(s => ({
      active: other, openTabs: [tab, other],
      bySession: { ...s.bySession, [otherKey]: { ...EMPTY_SESSION, messages } },
    }));
    show(other);
    await frames();
    store.setState({ active: tab });
    show(tab);
    await frames();
    check(el.isConnected && el.scrollTop === before, "history position lost on return");
    ack.resolve();
    await frames();
    await delta(1);
    check(el.scrollTop === before, "old acknowledgement jumped after tab switch");
    return;
  }
  pinned();
  if (scenario === "queue" || scenario === "manual") {
    await up();
    await send();
    check(store.getState().bySession[key].queue.length === 1, "expected queued prompt");
    if (scenario === "manual") {
      await up();
      document.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click();
      await frames();
      check(runs.length === 2, "expected manual launch");
    }
    pinned();
  }
  if (scenario === "prepend") {
    store.setState(s => {
      const session = s.bySession[key];
      const older = messages.slice(0, 12).map(m => ({ ...m, seq: m.seq - 12 }));
      return { bySession: { [key]: { ...session, messages: [...older, ...session.messages] } } };
    });
    await frames();
    pinned();
  }
  await delta(1);
  pinned();
  if (scenario === "toc") {
    check(document.querySelector("nav button[aria-controls]")?.textContent === "41/41", "stale directory");
  }
  if (scenario === "prepend") {
    const next = i18n.t("files.editorSearch.nextMatch");
    document.querySelector<HTMLButtonElement>(`[role="search"] button[aria-label="${next}"]`)!.click();
    await frames(20);
    check(gap() > 1000, "explicit search could not navigate after send");
  }
  if (scenario === "keyboard") {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp", bubbles: true }));
    el.scrollTop -= 600;
    await frames();
    check(gap() > 300, "page up did not scroll");
    const top = el.scrollTop;
    await delta(2);
    check(el.scrollTop === top, "new output overrode Page Up");
    return;
  }
  const paused = await up();
  await delta(2);
  check(el.scrollTop === paused, "new output interrupted reading");
}

run().then(() => { output.textContent = "PASS " + scenario; }).catch(error => {
  output.textContent = "FAIL " + scenario + " " + error;
});
