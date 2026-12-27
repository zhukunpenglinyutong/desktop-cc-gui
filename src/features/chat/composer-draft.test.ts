import { draftIpc } from "./chat-ipc-test-fixture";
import { deps, resetDraft } from "./chat-turn-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, routeRun } from "./store/stream";

vi.mock("@/lib/ipc", () => ({ ipc: draftIpc() }));

const WS = "/tmp/ws";
const PENDING = sessionKey("claude", null, WS);
const NATIVE = sessionKey("claude", "s-1", WS);

let runCounter = 0;
let runId: string;

function ev(seq: number, sessionId: string | null = "s-1"): EngineEventPayload {
  return { runId, sessionId, engine: "claude", seq, kind: "session", data: "s-1" };
}

function resetStore() {
  runId = `composer-draft-${++runCounter}`;
  resetDraft("claude");
}

describe("composer draft survives session-key changes", () => {
  beforeEach(resetStore);

  it("keeps the text typed for the next turn when a running turn re-announces its session id", () => {
    // Existing session, turn in flight: the user is already typing the next
    // message while the CLI's `system/init` announcement is still on its way.
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    routeRun(runId, NATIVE);
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      bySession: { [NATIVE]: { ...EMPTY_SESSION, streaming: true } },
      streamingByKey: { [NATIVE]: true },
      drafts: { [NATIVE]: "下一条消息还没发" },
    });

    handleEngineEvents([ev(1)], deps());

    expect(useChatStore.getState().drafts[NATIVE]).toBe("下一条消息还没发");
  });

  it("does not merge an unrelated stale pending chat into the running session", () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    routeRun(runId, NATIVE);
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      bySession: {
        // An aborted new chat in the same workspace that never adopted an id.
        [PENDING]: {
          ...EMPTY_SESSION,
          messages: [{ role: "user", text: "aborted", ts: "t", seq: 1 }],
          interrupted: true,
        },
        [NATIVE]: {
          ...EMPTY_SESSION,
          messages: [{ role: "user", text: "hello", ts: "t", seq: 1 }],
          streaming: true,
        },
      },
      streamingByKey: { [NATIVE]: true },
      drafts: { [PENDING]: "stale", [NATIVE]: "current" },
    });

    handleEngineEvents([ev(1)], deps());

    const state = useChatStore.getState();
    expect(state.bySession[NATIVE]?.messages.map((m) => m.text)).toEqual(["hello"]);
    expect(state.drafts[NATIVE]).toBe("current");
  });

  it("keeps text typed while a preassigned session id is being adopted", async () => {
    useChatStore.getState().startNewChat(WS);
    const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const runId = vi.mocked(ipc.sendMessage).mock.calls.at(-1)![0].runId!;
    // The user starts typing the next message while the CLI is still starting.
    useChatStore.getState().setDraft(PENDING, "next");
    response.resolve({ runId, sessionId: "s-1" });
    await sending;
    expect(useChatStore.getState().drafts[NATIVE]).toBe("next");
  });

  it("carries a pending-chat draft onto the adopted native key", () => {
    // Brand-new chat: the draft typed before the first send must follow the
    // session to its native key instead of being stranded on `new:`.
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    routeRun(runId, PENDING);
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      bySession: { [PENDING]: { ...EMPTY_SESSION, streaming: true } },
      streamingByKey: { [PENDING]: true },
      drafts: { [PENDING]: "草稿" },
    });

    handleEngineEvents([ev(1)], deps());

    const state = useChatStore.getState();
    expect(state.drafts[NATIVE]).toBe("草稿");
    expect(state.drafts[PENDING]).toBeUndefined();
  });

  it("carries the typed draft when the picker retargets a pending chat", () => {
    // The composer chip switched a never-sent tab from Claude to Codex. The
    // active key changes with the tab, so the draft has to move with it —
    // otherwise the field reads back as "" and the user's text vanishes.
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      drafts: { [PENDING]: "还没发出的草稿" },
    });

    useChatStore.getState().setActiveEngine("codex");

    const target = sessionKey("codex", null, WS);
    const state = useChatStore.getState();
    expect(state.active).toMatchObject({ engine: "codex", sessionId: null });
    expect(state.drafts[target]).toBe("还没发出的草稿");
    expect(state.drafts[PENDING]).toBeUndefined();
  });

  it("does not let an empty draft on the destination tab wipe the typed text", () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    const destination = { engine: "codex", sessionId: null, workspacePath: WS };
    const target = sessionKey("codex", null, WS);
    useChatStore.setState({
      openTabs: [tab, destination],
      active: tab,
      // An empty string is “nothing typed”, not a draft worth keeping.
      drafts: { [PENDING]: "正在写的草稿", [target]: "" },
    });

    useChatStore.getState().setActiveEngine("codex");

    const state = useChatStore.getState();
    expect(state.active).toBe(destination);
    expect(state.drafts[target]).toBe("正在写的草稿");
  });

  it("keeps the draft when a native session's picker changes engine", () => {
    const tab = { engine: "claude", sessionId: "s-1", workspacePath: WS };
    useChatStore.setState({
      openTabs: [tab],
      active: tab,
      drafts: { [NATIVE]: "下一条消息" },
    });

    useChatStore.getState().setActiveEngine("codex");

    expect(useChatStore.getState().drafts[NATIVE]).toBe("下一条消息");
  });
});
