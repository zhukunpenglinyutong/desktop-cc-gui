import { clearSelectedBot, freezeSelectedBotBlock, selectSelectedBot } from "@/features/bots/selected-bot";
import { buildBotBlock } from "./components/agent-block";
import { sha256Hex } from "@/lib/sha256";
import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as transport from "@/lib/transport";
import { ipc, type SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { useChatStore } from "./store";
import { EMPTY_SESSION, routeRun, runRouting, settledRuns, hasUnackedSend } from "./store/stream";
import { pendingRuns, runLifecycles, unregisterRunLifecycle } from "./store/engine-lifecycle";
import { listenEngineEvents } from "@/lib/events";
import { handleEngineEvents } from "./store/engine-events";
import { registerRuntimeSwitchHooks, registerTurnHooks } from "@/features/plugins/runtime/hooks";

describe("stop during an in-flight send", () => {
  beforeEach(resetStore);

  it("kills the run when Stop is pressed before sendMessage resolves", async () => {
    // Existing resumed session: the tab already carries a native id, so the
    // send takes the run-routing branch (no id adoption).
    const tab = { engine: "omp", sessionId: "sess-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });

    // Hold the actual launch open so Stop precedes its acknowledgement.
    const { promise, resolve: resolveSend } = Promise.withResolvers<{
      runId: string;
      sessionId: string | null;
    }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(promise);

    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    // User presses Stop mid-flight.
    await useChatStore.getState().interrupt();
    expect(useChatStore.getState().bySession["omp/sess-42"]?.interrupted).toBe(
      true,
    );
    // The stop could not have killed anything yet: no run id existed.
    expect(vi.mocked(ipc.interruptSession)).not.toHaveBeenCalledWith("run-9");

    resolveSend({ runId: "run-9", sessionId: null });
    expect(await sending).toBe(false);

    // sendPrompt saw the interrupted flag once the ids materialized and
    // killed the run that Stop could not reach.
    expect(vi.mocked(ipc.interruptSession)).toHaveBeenCalledWith("run-9");
  });

  it("does not launch a stopped before-turn generation after a replacement starts", async () => {
    const tab = { engine: "omp", sessionId: "preparing-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const preparation = Promise.withResolvers<void>();
    const beforeTurns: string[] = [];
    const started: string[] = [];
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.stop-preparation", {
      beforeTurn: (event) => {
        beforeTurns.push(event.turnId);
        if (beforeTurns.length === 1) return preparation.promise;
      },
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push(event.turnId); },
    });
    const first = useChatStore.getState().send("stopped", []);
    try {
      await vi.waitFor(() => expect(beforeTurns).toHaveLength(1));
      await useChatStore.getState().interrupt();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(started).toEqual([]);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-replacement", sessionId: "preparing-42" });
      await useChatStore.getState().send("replacement", []);
      preparation.resolve();
      await first;
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(started).toEqual([beforeTurns[1]]);
      handleEngineEvents([
        { runId: "run-replacement", sessionId: "preparing-42", engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual(started);
    } finally {
      preparation.resolve();
      await first;
      dispose();
    }
  });

  it("cancels only the old run when its acknowledgement follows a replacement launch", async () => {
    const tab = { engine: "omp", sessionId: "overlap-session", workspacePath: WS };
    const key = "omp/overlap-session";
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const oldLaunch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldLaunch.promise);
    const started: string[] = [];
    const finished: Array<{ turnId: string; status: string }> = [];
    const dispose = registerTurnHooks("test.overlapping-launches", {
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push({ turnId: event.turnId, status: event.status }); },
    });
    const oldSending = useChatStore.getState().send("first", []);
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      await useChatStore.getState().interrupt();
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-overlap-b", sessionId: tab.sessionId });
      await useChatStore.getState().send("replacement", []);
      const replacementTurnId = started[1];
      vi.mocked(ipc.interruptSession).mockClear();
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      expect(ipc.interruptSession).toHaveBeenCalledWith("run-overlap-a");
      expect(ipc.interruptSession).not.toHaveBeenCalledWith(tab.sessionId);
      expect(ipc.interruptSession).not.toHaveBeenCalledWith("run-overlap-b");
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      expect(finished).toEqual([{ turnId: started[0], status: "cancelled" }]);
      handleEngineEvents([
        { runId: "run-overlap-b", sessionId: tab.sessionId, engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual([
        { turnId: started[0], status: "cancelled" },
        { turnId: replacementTurnId, status: "completed" },
      ]);
    } finally {
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      dispose();
    }
  });
});
describe("Claude parked send ownership", () => {
  const tab = { engine: "claude", sessionId: "ownership", workspacePath: WS };
  const key = "claude/ownership";
  const get = useChatStore.getState;
  const mention = "@/home/pasted-texts/paste-first.txt";
  const originalText = "文".repeat(4001);
  const pastedTexts = { [mention]: { inserted: mention + " ", original: originalText } };
  beforeEach(() => {
    resetStore();
    useChatStore.setState({ active: tab, openTabs: [tab], composerAttachments: {},
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
  });

  it.each([true, false])("retries the original paste and computer-use grant after forkText and withdrawal (%s)", async original => {
    const guard = vi.spyOn(await import("./computer-use"), "computerUseRefusalKey").mockReturnValue(null);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
        return { runId: runId!, sessionId: tab.sessionId, forkText: originalText };
      }).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
      await expect(get().send(mention, [], { computerUse: original, pastedTexts })).resolves.toBe(true);
      await expect(get().send("withdrawn", [], { computerUse: !original })).resolves.toBe(false);
      expect(get().bySession[key].error).toBe(i18n.t("chat.followupChanged"));
      expect(get().drafts[key]).toBe("withdrawn");
      await expect(get().resendLastUser(key)).resolves.toBe(true);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(3);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: mention, pastedTexts, computerUse: original }));
    } finally {
      guard.mockRestore();
    }
  });

  it.each(["CCGUI_FOLLOWUP_CHANGED", "invalid image"])("merges a rejected paste with new draft text, pastes and images (%s)", async failure => {
    const next = "@/home/pasted-texts/paste-next.txt";
    const nextPaste = { [next]: { inserted: next + " ", original: "next".repeat(1200) } };
    const preview = { name: "new.png", url: "preview" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new text " + next);
      get().setComposerAttachments(key, {
        images: ["new.png"], previews: { "new.png": preview }, error: null, pastedTexts: nextPaste,
      });
      throw Error(failure);
    });
    const stale = "@/home/pasted-texts/paste-removed.txt";
    await get().send("read " + mention, ["old.png"], {
      pastedTexts: { ...pastedTexts, [stale]: { inserted: stale, original: "removed" } },
    });
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ pastedTexts }));
    expect(get().bySession[key].messages).toHaveLength(0);
    expect(get().drafts[key]).toBe("read " + mention + "\nnew text " + next);
    expect(get().composerAttachments[key]).toEqual({
      pastedTexts: { ...pastedTexts, ...nextPaste },
      images: ["old.png", "new.png"], previews: { "new.png": preview }, error: null,
    });
  });

  it("restores a withdrawn paste without images even above the retry cache budget", async () => {
    const largePaste = { [mention]: { inserted: mention, original: "x".repeat(2 * 1024 * 1024 + 1) } };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new text");
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send(mention, [], { pastedTexts: largePaste });
    expect(get().drafts[key]).toBe(mention + "\nnew text");
    expect(get().composerAttachments[key]?.pastedTexts).toEqual(largePaste);
  });

  it.each([0, 1])("counts UTF-8 references and CRLF exactly at the 2 MiB retry budget + %i byte", async extra => {
    const inserted = mention + " ";
    const encoder = new TextEncoder();
    const available = 2 * 1024 * 1024 - encoder.encode(mention + inserted).length + extra;
    const original = "😀\r\n".repeat(Math.floor(available / 6)) + "a".repeat(available % 6);
    expect(encoder.encode(mention + inserted + original)).toHaveLength(2 * 1024 * 1024 + extra);
    const payload = { [mention]: { inserted, original } };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
      return { runId: runId!, sessionId: tab.sessionId };
    });
    await expect(get().send(mention, [], { pastedTexts: payload })).resolves.toBe(true);
    if (extra) {
      await expect(get().resendLastUser(key)).resolves.toBe(false);
      expect(get().bySession[key].error).toBe(i18n.t("chat.longPasteReattach"));
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      return;
    }
    await expect(get().resendLastUser(key)).resolves.toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(vi.mocked(ipc.sendMessage).mock.lastCall?.[0].pastedTexts?.[mention].original === original).toBe(true);
  });

  it("retires the previous paste after a successful non-paste send", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
      return { runId: runId!, sessionId: tab.sessionId, forkText: originalText };
    });
    await get().send(mention, [], { pastedTexts });
    const previous = get().bySession[key];
    await expect(get().send("accepted", [])).resolves.toBe(true);
    // Expose the same predecessor row again. Its WeakMap entry must be gone
    // even while the original row object is still reachable.
    useChatStore.setState({ bySession: { [key]: previous }, streamingByKey: {} });
    await expect(get().resendLastUser(key)).resolves.toBe(false);
    expect(get().bySession[key].error).toBe(i18n.t("chat.longPasteReattach"));
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  });

  it("keeps the newer paste retryable when an older forkText ACK arrives after native session adoption", async () => {
    const pending = { ...tab, sessionId: null };
    useChatStore.setState({ active: pending, openTabs: [pending], bySession: {} });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([
        { ...pending, runId: runId!, kind: "session", seq: 1, data: tab.sessionId },
        { ...tab, runId: runId!, kind: "done", seq: 2, data: {} },
      ], engineDeps());
      await get().send(mention, [], { pastedTexts });
      return { runId: runId!, sessionId: tab.sessionId, forkText: "first" };
    }).mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
      return { runId: runId!, sessionId: tab.sessionId, forkText: originalText };
    });
    await get().send("first", []);
    expect(get().active?.sessionId).toBe(tab.sessionId);
    expect(get().bySession[key].messages.map(row => row.forkText)).toEqual(["first", originalText]);
    await expect(get().resendLastUser(key)).resolves.toBe(true);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ sessionId: tab.sessionId, prompt: mention, pastedTexts }));
  });

  it.each([true, false])("resends only the original computer-use grant (%s)", async original => {
    const guard = vi.spyOn(await import("./computer-use"), "computerUseRefusalKey").mockReturnValue(null);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
        return { runId: runId!, sessionId: tab.sessionId };
      }).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
      await get().send("original", [], { computerUse: original });
      await get().send("withdrawn", [], { computerUse: !original });
      await get().resendLastUser(key);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "original", computerUse: original }));
    } finally {
      guard.mockRestore();
    }
  });

  it.each(["CCGUI_FOLLOWUP_CHANGED", "invalid image"])("restores the rejected send before releasing the queue (%s)", async failure => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      throw Error(failure);
    }).mockImplementationOnce(async ({runId}) => ({runId: runId!, sessionId: tab.sessionId}));
    await get().send("unsent", ["old.png"]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
    expect(get().drafts[key]).toBe("unsent\nnew");
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it("restores a late rejection without disturbing a replacement send", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      await get().send("replacement", []);
      throw Error("invalid image");
    }).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: tab.sessionId }));
    await get().send(mention, ["old.png"], { pastedTexts });
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["replacement"]);
    expect(get().drafts[key]).toBe(mention + "\nnew");
    expect(get().composerAttachments[key].pastedTexts).toEqual(pastedTexts);
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it.each(["success", "stop"])("holds the queue across the old done and the new launch (%s)", async outcome => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const old = { ...tab, runId: "parked-owner" };
    const ack = Promise.withResolvers<void>();
    const ready = Promise.withResolvers<void>();
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...old, seq: 2, kind: "turn_resumed", data: null },
        { ...old, seq: 3, kind: "delta", data: "background" },
        { ...old, seq: 4, kind: "done", data: {} }]);
      ready.resolve();
      await ack.promise;
      return { runId: runId!, sessionId: tab.sessionId };
    });
    const send = get().send("interject", []);
    await ready.promise;
    const next = { ...tab, runId: vi.mocked(ipc.sendMessage).mock.calls[0][0].runId! };
    try {
      expect(get().bySession[key].streaming).toBe(true);
      expect(get().streamingByKey[key]).toBe(true);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
      emit([{ ...next, seq: 1, kind: "launch", data: { model: "claude" } }]);
      if (outcome === "stop") await get().interrupt();
    } finally {
      ack.resolve();
      await send;
    }
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    emit([{ ...next, seq: 2, kind: "delta", data: "new answer" },
      { ...next, seq: 3, kind: "done", data: {} }]);
    if (outcome === "stop") {
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
    } else {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      expect(get().bySession[key].messages.slice(-2).map(m => m.text)).toEqual(["new answer", "queued"]);
    }
  });

  it("restores missing images even when the old reply has already finished", async () => {
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }], engineDeps());
      throw Error("image not found");
    });
    await get().send("unsent", ["missing.png"]);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background"]);
    expect(get().drafts[key]).toBe("unsent");
    expect(get().composerAttachments[key].images).toEqual(["missing.png"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it.each([true, false])("keeps uncertain delivery visible without retrying (old error first %s)", async early => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    const failOld = () => emit([{ ...e, seq: 4, kind: "error", data: "old failed" }]);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }]);
      if (early) failOld();
      throw Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    });
    const prompt = "possibly sent " + mention;
    await get().send(prompt, [], { pastedTexts });
    if (!early) failOld();
    emit([{ ...e, seq: 5, kind: "warn", data: "late stderr" }]);
    const session = get().bySession[key];
    expect(session.error).toBe(i18n.t("chat.followupDeliveryUnknown"));
    expect(session.messages.map(m => m.text)).toContain(prompt);
    expect(get().drafts[key]).toBeFalsy();
    expect(get().composerAttachments[key]).toBeUndefined();
    expect(session.queue.map(item => item.text)).toEqual(["later"]);
    expect(session.streaming).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("replays a foreign provisional done, resumption and answer in order", async () => {
    const e = { ...tab, runId: "other-auto" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "delta", data: "first" },
        { ...e, seq: 3, kind: "done", data: { awaitingFollowup: true } }], engineDeps());
      handleEngineEvents([{ ...e, seq: 4, kind: "turn_resumed", data: null },
        { ...e, seq: 5, kind: "delta", data: "last" },
        { ...e, seq: 6, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "last"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("routes an unidentified prefix once a different session is known", async () => {
    const e = { ...tab, sessionId: "other-session", runId: "other-prefix" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, sessionId: null, seq: 1, kind: "delta", data: "prefix" },
        { ...e, seq: 2, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession["claude/other-session"].messages.map(m => m.text)).toEqual(["prefix"]);
  });

  it("does not drain between a buffered provisional done and its resumption", async () => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const e = { ...tab, runId: "remote-resuming" };
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 1, kind: "delta", data: "first" },
        { ...e, seq: 2, kind: "done", data: { awaitingFollowup: true } },
        { ...e, seq: 3, kind: "turn_resumed", data: null },
        { ...e, seq: 4, kind: "delta", data: "final" }]);
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].queue.map(item => item.text)).toEqual(["later"]);
    emit([{ ...e, seq: 5, kind: "done", data: {} }]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "final", "later"]);
  });

  it("replays foreign question and plan settlements after the cards", async () => {
    const e = { ...tab, runId: "other-approval" };
    const plan = { ...e, planId: "p", revision: 1, title: "Plan", content: "Steps", status: "awaiting_review" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "question", data: { requestId: "r", permission: { toolName: "Read", input: {} } } },
        { ...e, seq: 3, kind: "question_settled", data: { requestId: "r", decision: "deny" } },
        { ...e, seq: 4, kind: "plan_review", data: plan },
        { ...e, seq: 5, kind: "done", data: {} },
        { ...e, seq: 6, kind: "plan_review_settled", data: { ...plan, status: "expired" } }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    const rows = get().bySession[key].messages;
    expect(rows.find(m => m.question)?.question?.status).toBe("dismissed");
    expect(rows.find(m => m.planReview)?.planReview?.status).toBe("expired");
  });

  it("replays a legacy backend's early answer after its ACK confirms ownership", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.legacy-owner", { afterTurn: finished });
    const e = { ...tab, runId: "legacy-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([
          ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq, kind: "delta" as const, data: "字" })),
          { ...e, seq: 300, kind: "done", data: {} },
        ], engineDeps());
        expect(finished).not.toHaveBeenCalled();
        return { runId: e.runId, sessionId: e.sessionId };
      });
      await get().send("local", []);
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0]).toMatchObject({ status: "completed", runId: e.runId });
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["local", "字".repeat(300)]);
    } finally {
      dispose();
    }
  });

  it.each(["beforeSwitch", "beforeTurn"])("withdraws a send replaced during %s without losing its draft", async hook => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const gate = Promise.withResolvers<void>();
    const entered = Promise.withResolvers<void>();
    const pause = () => { entered.resolve(); return gate.promise; };
    if (hook === "beforeSwitch") {
      useChatStore.setState({ pendingRuntimeSwitch: {
        sourceEngine: "codex", sourceSessionId: "source", targetEngine: tab.engine,
        targetSessionId: tab.sessionId, workspacePath: tab.workspacePath,
      } });
    }
    const dispose = hook === "beforeSwitch"
      ? registerRuntimeSwitchHooks("test.prepare-queue", { beforeSwitch: pause })
      : registerTurnHooks("test.prepare-queue", { beforeTurn: pause });
    try {
      const first = get().send("unsent", ["lost.png"]);
      await entered.promise;
      get().queueMessage("queued", [], undefined, tab);
      const e = { ...tab, runId: "parked-owner" };
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      gate.resolve();
      await first;
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
      expect(get().drafts[key]).toBe("unsent");
      expect(get().composerAttachments[key].images).toEqual(["lost.png"]);
    } finally {
      gate.resolve();
      dispose();
    }
  });

  it("keeps an automatically resumed run alive after an image error", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      const e = { ...tab, runId: "parked-owner" };
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }], engineDeps());
      throw Error("image not found");
    });
    await get().send("rejected", ["missing.png"]);
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().streamingByKey[key]).toBe(true);
    expect(get().drafts[key]).toBe("rejected");
    handleEngineEvents([{ ...tab, runId: "parked-owner", seq: 3, kind: "done", data: {} }], engineDeps());
  });

  it("settles an oversized early answer and marks the local history for recovery", async () => {
    const e = { ...tab, runId: "large-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        { ...e, seq: 1, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    expect(get().bySession[key].streaming).toBe(false);
    expect(get().bySession[key].historyEvicted).toBe(true);
  });

  it.each(["before", "after", "queued"])("recovers oversized early replies on error (%s ACK / successor)", async timing => {
    const event = { ...tab, runId: "large-error-" + timing };
    const failure = { ...event, seq: 1, kind: "error" as const, data: "disconnected" };
    const meta = { ...tab, title: "existing", updatedAt: 1, messageCount: 1 };
    useChatStore.setState({ sessions: [meta] as SessionMeta[] });
    const page = vi.mocked(ipc.loadSessionPage);
    const reloads = () => page.mock.calls.filter(call => call[4] === true);
    page.mockClear().mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "补回的回答🙂", ts: null }],
      nextBefore: null, subagentHistory: [],
    });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...event, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        ...(timing === "before" ? [failure] : []),
      ], engineDeps());
      return { runId: event.runId, sessionId: event.sessionId };
    });
    await get().send("local", []);
    if (timing !== "before") {
      expect(get().bySession[key].historyEvicted).toBe(true);
      expect(reloads()).toHaveLength(0);
      const deps = engineDeps();
      if (timing === "queued") {
        deps.drainQueue = () => {
          routeRun("queued-recovery", key);
          useChatStore.setState(s => ({
            streamingByKey: { [key]: true },
            bySession: { [key]: { ...s.bySession[key], streaming: true } },
          }));
        };
      }
      handleEngineEvents([failure, failure], deps);
      if (timing === "queued") {
        await Promise.resolve();
        expect(reloads()).toHaveLength(0);
        handleEngineEvents([{ ...event, runId: "queued-recovery", seq: 2, kind: "done", data: {} }], engineDeps());
      }
    }
    await vi.waitFor(() => expect(get().bySession[key].historyEvicted).toBe(false));
    expect(reloads()).toHaveLength(1);
    expect(get().bySession[key].messages.at(-1)?.text).toBe("补回的回答🙂");
    if (timing !== "queued") expect(get().bySession[key].error).toBe("disconnected");
  });

  it("reloads history after done when oversized early events arrived before ACK", async () => {
    const e = { ...tab, runId: "large-still-streaming" };
    const meta: SessionMeta = {
      ...tab, title: "t", filePath: "/ws/ownership", fileSize: 10, fileMtimeMs: 1,
      preview: "", createdAt: 1, updatedAt: 1, messageCount: 1, pinned: false, customTitle: null,
    };
    const originalReload = get().reloadSession;
    const reloadSession = vi.fn().mockResolvedValue(undefined);
    useChatStore.setState({ sessions: [meta], reloadSession });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().bySession[key].historyEvicted).toBe(true);
    expect(reloadSession).not.toHaveBeenCalled();

    handleEngineEvents([{ ...e, seq: 1, kind: "done", data: {} }], engineDeps());
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(false);
    expect(reloadSession).toHaveBeenCalledTimes(1);
    expect(reloadSession).toHaveBeenCalledWith(meta);
    useChatStore.setState({ reloadSession: originalReload });
  });

  it("preserves alternating early thinking and text beyond the old event cap", async () => {
    const e = { ...tab, runId: "mixed-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq,
          kind: seq % 2 ? "thinking" as const : "delta" as const, data: String(seq) + "|" })),
        { ...e, seq: 300, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    const rows = get().bySession[key].messages.slice(1);
    for (const [offset, role] of ["assistant", "thinking"].entries()) {
      expect(rows.filter(m => m.role === role).map(m => m.text).join("")).toBe(
        Array.from({ length: 150 }, (_, i) => (2 * i + offset) + "|").join(""),
      );
    }
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("does not give a foreign turn the local afterTurn hook", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.foreign", { afterTurn: finished });
    const e = { ...tab, runId: "foreign-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
          { ...e, seq: 2, kind: "delta", data: "remote" }], engineDeps());
        throw Error("CCGUI_FOLLOWUP_CHANGED");
      });
      await get().send("local", []);
      handleEngineEvents([{ ...e, seq: 3, kind: "done", data: {} }], engineDeps());
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0].status).toBe("failed");
      expect(get().bySession[key].messages.map(m => m.text)).toContain("remote");
    } finally {
      dispose();
    }
  });

  it("send inherits remote historySource from catalog when bySession has no prior source", async () => {
    const remoteMeta: SessionMeta = {
      engine: "codex",
      sessionId: "remote-send-1",
      workspacePath: WS,
      filePath: "",
      fileSize: 0,
      fileMtimeMs: 0,
      title: "remote",
      preview: "",
      createdAt: null,
      updatedAt: null,
      messageCount: 1,
      pinned: false,
      customTitle: null,
      remote: true,
      remotePath: "/home/u/.codex/sessions/remote-send-1.jsonl",
    };
    const remoteTab = { engine: "codex", sessionId: "remote-send-1", workspacePath: WS };
    useChatStore.setState({
      sessions: [remoteMeta],
      active: remoteTab,
      openTabs: [remoteTab],
      bySession: {},
    });
    await useChatStore.getState().send("hello remote", []);
    expect(useChatStore.getState().bySession["codex/remote-send-1"]?.historySource).toEqual({
      workspacePath: WS,
      remote: true,
      remotePath: remoteMeta.remotePath,
      filePath: "",
    });

    const oldPath = remoteMeta.remotePath;
    const updated = { ...remoteMeta, remotePath: "/home/u/.codex/sessions/new.jsonl" };
    useChatStore.setState({
      sessions: [updated], streamingByKey: {},
      bySession: { "codex/remote-send-1": {
        ...useChatStore.getState().bySession["codex/remote-send-1"], streaming: false,
      } },
    });
    await useChatStore.getState().send("new question", []);
    const changed = useChatStore.getState().bySession["codex/remote-send-1"];
    expect(changed.messages.map((m) => m.text)).toEqual(["new question"]);
    expect(changed.historySource?.remotePath).not.toBe(oldPath);
    expect(changed.historySource?.remotePath).toBe(updated.remotePath);

    // When a stale historySource from another workspace (or missing remote info)
    // is already cached under the shared sessionKey, send refreshes it from the
    // matching catalog entry rather than keeping the wrong workspace/source.
    useChatStore.setState({
      sessions: [remoteMeta],
      active: remoteTab,
      openTabs: [remoteTab],
      bySession: {
        "codex/remote-send-1": {
          ...useChatStore.getState().bySession["codex/remote-send-1"],
          streaming: false,
          historySource: { workspacePath: "/other/ws", remote: false, filePath: "/other/ws/stale.jsonl" },
        },
      },
      streamingByKey: {},
    });
    await useChatStore.getState().send("hello again", []);
    expect(useChatStore.getState().bySession["codex/remote-send-1"]?.historySource).toEqual({
      workspacePath: WS,
      remote: true,
      remotePath: remoteMeta.remotePath,
      filePath: "",
    });
  });
});

describe("Web send delivery ownership", () => {
  const get = useChatStore.getState;
  const tab = { engine: "claude", sessionId: "delivery", workspacePath: WS };
  const key = "claude/delivery";
  const mention = "@/home/pasted-texts/paste-00000000-0000-0000-0000-000000000004.txt";
  const pastedTexts = { [mention]: { inserted: mention + " ", original: "文😀".repeat(4001) } };
  const send = vi.mocked(ipc.sendMessage);
  let reconnect: () => void;
  const off = vi.fn();
  const finished = vi.fn();
  let dispose: () => void;
  beforeEach(() => {
    resetStore();
    vi.clearAllMocks();
    useChatStore.setState({ active: tab, openTabs: [tab], sessions: [], composerAttachments: {} });
    vi.spyOn(transport, "onWebReconnect").mockImplementation(check => { reconnect = check; return off; });
    dispose = registerTurnHooks("test.delivery", { afterTurn: finished });
  });
  afterEach(() => {
    dispose();
    for (const [args] of send.mock.calls) unregisterRunLifecycle(args.runId!);
    vi.restoreAllMocks();
  });

  function answer(runId: string) {
    handleEngineEvents([
      { ...tab, runId, seq: 1, kind: "launch", data: { model: "test" } },
      { ...tab, runId, seq: 2, kind: "message", data: { role: "assistant", text: "回答😀" } },
    ], engineDeps());
  }

  function done(runId: string) {
    const terminal = { ...tab, runId, seq: 3, kind: "done" as const, data: {} };
    handleEngineEvents([terminal, terminal], engineDeps());
  }

  it.each([true, false])("keeps the pair and route across disconnect and an active reconnect (paste=%s)", async long => {
    const text = long ? mention : "short";
    send.mockImplementationOnce(async ({ runId }) => {
      answer(runId!);
      get().queueMessage("later", []);
      throw new transport.SendDeliveryUnknownError();
    });
    await expect(get().send(text, [], long ? { pastedTexts } : undefined)).resolves.toBe(false);
    const { runId } = send.mock.calls[0][0];
    expect(runRouting.get(runId!)).toBe(key);
    expect(pendingRuns.has(runId!)).toBe(false);
    expect(hasUnackedSend(key)).toBe(false);
    expect(get().bySession[key]).toMatchObject({ streaming: true, deliveryUncertain: true });
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([text, "回答😀"]);
    expect(get().drafts[key]).toBeFalsy();
    expect(get().composerAttachments[key]).toBeUndefined();
    expect(await get().resendLastUser(key)).toBe(false);
    expect(await get().send(text, [])).toBe(false);
    expect(await get().sendQueuedNow(get().bySession[key].queue[0].id, key)).toBe(false);
    expect(ipc.interruptSession).not.toHaveBeenCalled();
    expect(finished).not.toHaveBeenCalled();
    expect(ipc.liveRuns).not.toHaveBeenCalled();
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([runId!]);
    reconnect();
    await vi.waitFor(() => expect(get().bySession[key].deliveryUncertain).toBe(false));
    expect(ipc.liveRuns).toHaveBeenCalledExactlyOnceWith([runId]);
    expect(get().bySession[key].streaming).toBe(true);
    expect(await get().send(text, [])).toBe(false);
    done(runId!);
    answer(runId!);
    await vi.waitFor(() => expect(finished).toHaveBeenCalledOnce());
    expect(finished).toHaveBeenCalledWith(expect.objectContaining({ status: "completed" }));
    expect(off).toHaveBeenCalledOnce();
    expect(runRouting.has(runId!)).toBe(false);
    expect(runLifecycles.has(runId!)).toBe(false);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([text, "回答😀"]);
    expect(send).toHaveBeenCalledOnce();
  });

  it.each([true, false])("checks the adopted session when the owner is no longer running (saved=%s)", async saved => {
    const pending = { ...tab, sessionId: null };
    useChatStore.setState({ active: pending, openTabs: [pending] });
    send.mockImplementationOnce(async ({ runId }) => {
      handleEngineEvents([{ ...pending, runId: runId!, seq: 0, kind: "session", data: tab.sessionId }], engineDeps());
      answer(runId!);
      throw new transport.SendDeliveryUnknownError();
    });
    await get().send(mention, [], { pastedTexts });
    const runId = send.mock.calls[0][0].runId!;
    const other = { ...tab, sessionId: "other" };
    useChatStore.setState({ active: other, openTabs: [tab, other], drafts: { "claude/other": "another draft" } });
    const load = vi.mocked(ipc.loadSessionPage);
    load.mockClear().mockResolvedValueOnce({
      messages: saved ? [
        { role: "user", text: mention, seq: 1, ts: null },
        { role: "assistant", text: "回答😀 完整", seq: 2, ts: null },
      ] : [], nextBefore: null, subagentHistory: [],
    });
    reconnect();
    await vi.waitFor(() => expect(off).toHaveBeenCalledOnce());
    expect(ipc.liveRuns).toHaveBeenCalledExactlyOnceWith([runId]);
    expect(load).toHaveBeenCalledWith(tab.engine, tab.sessionId, expect.any(Number), null, true);
    expect(get().bySession[key].streaming).toBe(false);
    expect(get().streamingByKey[key]).toBeFalsy();
    expect(get().drafts).toEqual({ "claude/other": "another draft" });
    expect(get().active).toEqual(other);
    expect(runRouting.has(runId)).toBe(false);
    expect(settledRuns.has(runId)).toBe(true);
    done(runId);
    answer(runId);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([mention, saved ? "回答😀 完整" : "回答😀"]);
    expect(send).toHaveBeenCalledOnce();
    expect(finished).toHaveBeenCalledOnce();
  });

  it.each(["disconnect before send", "explicit refusal"])("restores original input once on %s", async reason => {
    send.mockRejectedValueOnce(new Error(reason));
    const draftText = "  " + mention + "  ";
    await get().send(mention, ["a.png"], { draftText, pastedTexts });
    expect(get().bySession[key]).toMatchObject({ messages: [], streaming: false });
    expect(get().drafts[key]).toBe(draftText);
    expect(get().composerAttachments[key]).toMatchObject({ images: ["a.png"], pastedTexts });
    expect(transport.onWebReconnect).not.toHaveBeenCalled();
    expect(send).toHaveBeenCalledOnce();
  });

  it("keeps a send with no early events through a failed check and a second reconnect", async () => {
    send.mockRejectedValueOnce(new transport.SendDeliveryUnknownError());
    await get().send(mention, [], { pastedTexts });
    const id = send.mock.calls[0][0].runId!;
    expect(get().bySession[key]).toMatchObject({ streaming: true, deliveryUncertain: true });
    vi.mocked(ipc.liveRuns).mockRejectedValueOnce(Error("offline")).mockResolvedValueOnce([]);
    await reconnect();
    expect(runRouting.get(id)).toBe(key);
    expect(off).not.toHaveBeenCalled();
    vi.mocked(ipc.loadSessionPage).mockRejectedValueOnce(Error("history unavailable"));
    await reconnect();
    expect(get().bySession[key]).toMatchObject({ streaming: false, deliveryUncertain: true });
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([mention]);
    expect(get().drafts[key]).toBeFalsy();
    expect(get().composerAttachments[key]).toBeUndefined();
    expect(await get().resendLastUser(key)).toBe(false);
    expect(off).toHaveBeenCalledOnce();
    expect(runRouting.has(id)).toBe(false);
    expect(send).toHaveBeenCalledOnce();
  });

  it("does not put a rejected host launch into the user's draft or grant retry", async () => {
    get().setDraft(key, "user draft");
    send.mockRejectedValueOnce(Error("refused"));
    const onStarted = vi.fn();
    await expect(get().send("host input", ["host.png"], { onStarted })).rejects.toThrow("refused");
    expect(onStarted).not.toHaveBeenCalled();
    expect(get().drafts[key]).toBe("user draft");
    expect(get().composerAttachments[key]).toBeUndefined();
    expect(await get().resendLastUser(key)).toBe(false);
    expect(send).toHaveBeenCalledOnce();
  });

  it("does not withdraw an observed reply on a late error, and ignores a check overtaken by Stop", async () => {
    send.mockImplementationOnce(async ({ runId }) => {
      answer(runId!);
      throw new Error("late failure");
    });
    await get().send(mention, [], { pastedTexts });
    const id = send.mock.calls[0][0].runId!;
    const activity = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(activity.promise);
    reconnect();
    await get().interrupt(tab);
    expect(off).toHaveBeenCalledOnce();
    expect(await get().send("replacement", [])).toBe(true);
    activity.resolve([]);
    await activity.promise;
    done(id);
    answer(id);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([mention, "回答😀", "replacement"]);
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().drafts[key]).toBeFalsy();
    expect(send).toHaveBeenCalledTimes(2);
    expect(finished).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ status: "cancelled" }));
  });

  it.each(["ACK", "disconnect"])("settles a terminal before the %s only once", async result => {
    send.mockImplementationOnce(async ({ runId }) => {
      answer(runId!);
      done(runId!);
      if (result === "disconnect") throw new transport.SendDeliveryUnknownError();
      return { runId: runId!, sessionId: tab.sessionId };
    });
    await get().send(mention, [], { pastedTexts });
    await vi.waitFor(() => expect(finished).toHaveBeenCalledOnce());
    expect(finished).toHaveBeenCalledWith(expect.objectContaining({ status: "completed" }));
    expect(transport.onWebReconnect).not.toHaveBeenCalled();
    expect(get().bySession[key].messages.map(m => m.text)).toEqual([mention, "回答😀"]);
    expect(get().bySession[key].streaming).toBe(false);
    expect(get().drafts[key]).toBeFalsy();
    expect(send).toHaveBeenCalledOnce();
  });
});

describe("pinned bot preparation", () => {
  beforeEach(resetStore);

  it("sends on LAN HTTP without crypto.subtle and records the native recovered identity", async () => {
    const tab = { engine: "claude", sessionId: "lan-bot", workspacePath: WS };
    const block = buildBotBlock({ name: "Private", body: "private instructions" });
    selectSelectedBot(WS, tab.sessionId, { id: "bot-lan", name: "Private", avatar: { type: "emoji", value: "🤖" }, block });
    freezeSelectedBotBlock(WS, tab.sessionId, block);
    const mention = "@/home/pasted-texts/paste-lan.txt";
    const pastedTexts = { [mention]: { inserted: `${mention} `, original: "recovered prompt" } };
    const originalCrypto = globalThis.crypto;
    vi.stubGlobal("crypto", { randomUUID: () => originalCrypto.randomUUID(), getRandomValues: originalCrypto.getRandomValues.bind(originalCrypto) });
    const nativeHash = sha256Hex("recovered prompt" + block);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-lan", sessionId: tab.sessionId, agentPromptHash: nativeHash, forkText: "recovered prompt" + block });
    useChatStore.setState({ active: tab, openTabs: [tab] });
    try {
      await useChatStore.getState().send(`${mention} `, [], { pastedTexts });
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
        prompt: expect.stringContaining("private instructions"),
        pastedTexts,
      }));
      expect(ipc.recordAcceptedInternalFrames).toHaveBeenCalledWith("claude", tab.sessionId,
        [expect.stringContaining(nativeHash)], WS);
      expect(useChatStore.getState().bySession["claude/lan-bot"].messages[0].forkText).toBe("recovered prompt");
    } finally {
      vi.unstubAllGlobals();
      clearSelectedBot(WS, tab.sessionId);
    }
  });

  it("releases busy and reports a preparation error before sendMessage", async () => {
    const tab = { engine: "claude", sessionId: "preparation-failure", workspacePath: WS };
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const clone = vi.spyOn(globalThis, "structuredClone").mockImplementationOnce(() => { throw new Error("paste preparation failed"); });
    try {
      await useChatStore.getState().send("@/paste.txt", [], { pastedTexts: { "@/paste.txt": { inserted: "@/paste.txt", original: "long text" } } });
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(useChatStore.getState().drafts["claude/preparation-failure"]).toBe("@/paste.txt");
      expect(useChatStore.getState().composerAttachments["claude/preparation-failure"].pastedTexts)
        .toEqual({ "@/paste.txt": { inserted: "@/paste.txt", original: "long text" } });
      expect(useChatStore.getState().streamingByKey["claude/preparation-failure"]).toBeUndefined();
      expect(useChatStore.getState().bySession["claude/preparation-failure"]).toMatchObject({ streaming: false, turnStartedAt: null, error: "Error: paste preparation failed" });
    } finally { clone.mockRestore(); }
  });
});
