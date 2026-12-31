import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type ForkPlan, type SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { handleEngineEvents } from "../store/engine-events";
import { EMPTY_ATTACHMENTS } from "../store/attachments";
import { EMPTY_SESSION, runRouting } from "../store/stream";
import { SessionErrorBanner } from "./SessionErrorBanner";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
const tab = { engine: "codex", sessionId: "src", workspacePath: WS };
const key = "codex/src";
const channel = { providerId: "cc-12", modelProvider: "relay" };
const plan: ForkPlan = {
  sourceEngine: "codex", sourceSessionId: "src", targetSessionId: "branch", atTip: true, sourceTitle: "对话",
};
const pending = { text: "待发送", id: "next", images: [], queuedAt: 1 };
let root: Root;
let container: HTMLDivElement;

beforeEach(async () => {
  resetStore();
  vi.mocked(ipc.loadSessionPage).mockClear();
  vi.mocked(ipc.forkSession).mockReset().mockResolvedValue(plan);
  await i18n.changeLanguage("zh");
  useChatStore.setState({
    active: tab, activeEngine: "codex", openTabs: [tab], providers: { codex: "different-default" },
    composerAttachments: {},
    sessions: [{ ...tab, title: "对话" } as SessionMeta],
    bySession: { [key]: { ...EMPTY_SESSION, streaming: true, activeProvider: channel.providerId, queue: [pending] } },
  });
  runRouting.set("r1", key);
  handleEngineEvents([{
    engine: "codex", sessionId: "src", runId: "r1", seq: 1, kind: "error",
    data: "CCGUI_CODEX_PROVIDER_CONFLICT:" + JSON.stringify({ ...channel, requiredProvider: "custom" }),
  }], engineDeps());
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(
    <SessionErrorBanner
      active={tab}
      channels={[{ id: channel.providerId, label: "目标渠道" }]}
      message={useChatStore.getState().bySession[key].error!}
      onDismiss={() => useChatStore.getState().dismissSessionError(key)}
    />,
  ));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

async function click(label: string) {
  const button = Array.from(document.querySelectorAll("button")).find(item => item.textContent === label);
  expect(button, label).toBeDefined();
  await act(async () => button!.click());
}

it("asks before copying history, then opens the pinned branch without sending or moving the queue", async () => {
  await click("用当前渠道续聊");
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog.textContent).toContain("目标渠道");
  expect(dialog.textContent).toContain("relay");
  expect(dialog.textContent).toContain("手动发送");
  await click(i18n.t("common.cancel"));
  expect(ipc.forkSession).not.toHaveBeenCalled();
  await click("用当前渠道续聊");
  await click("创建分支");
  expect(ipc.forkSession).toHaveBeenCalledExactlyOnceWith("codex", "src", null, channel);
  const state = useChatStore.getState();
  expect(state.active?.sessionId).toBe("branch");
  expect(state.openTabs).toHaveLength(2);
  expect(state.bySession[key]).toMatchObject({ error: null, queue: [pending] });
  expect(state.bySession["codex/branch"]).toMatchObject({ activeProvider: "cc-12", queue: [] });
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  await act(async () => { await state.send("继续", []); });
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ sessionId: "branch", providerId: "cc-12" }));
});

it.each(["switched", "running", "channel", "error", "remote"])("invalidates a confirmation when %s", async change => {
  await click("用当前渠道续聊");
  const state = useChatStore.getState();
  const session = state.bySession[key];
  const selected = session.codexProviderConflict!.channel;
  await act(async () => {
    if (change === "switched") useChatStore.setState({ active: { ...tab, sessionId: "other" } });
    else if (change === "remote") useChatStore.setState({ sessions: [{ ...state.sessions[0], remote: true }] });
    else {
      const patch = change === "running" ? { streaming: true }
        : change === "channel" ? { activeProvider: "new-choice" } : { error: "new error" };
      useChatStore.setState({ bySession: { [key]: { ...session, ...patch } } });
    }
  });
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(container.textContent).not.toContain("用当前渠道续聊");
  await state.forkSession("codex", "src", WS, null, selected);
  expect(ipc.forkSession).not.toHaveBeenCalled();
});

it("keeps focus on a different tab when the branch finishes late", async () => {
  const response = Promise.withResolvers<ForkPlan>();
  vi.mocked(ipc.forkSession).mockReturnValueOnce(response.promise);
  await click("用当前渠道续聊");
  await click("创建分支");
  expect(ipc.forkSession).toHaveBeenCalledOnce();
  await act(async () => {
    useChatStore.setState({ active: { ...tab, sessionId: "other" } });
    response.resolve(plan);
  });
  expect(useChatStore.getState().active?.sessionId).toBe("other");
  expect(ipc.loadSessionPage).not.toHaveBeenCalledWith("codex", "branch", 100);
});

it("reports a channel change without opening a branch or sending anything", async () => {
  vi.mocked(ipc.forkSession).mockRejectedValueOnce("CCGUI_CODEX_CHANNEL_CHANGED");
  await click("用当前渠道续聊");
  await click("创建分支");
  const state = useChatStore.getState();
  expect(state.actionError).toContain("渠道配置已更改");
  expect(state.openTabs).toEqual([tab]);
  expect(state.bySession[key].queue).toEqual([pending]);
  expect(ipc.sendMessage).not.toHaveBeenCalled();
});

it.each(["empty", "editing", "edited-later"])("only offers the exact unsent input as a draft (%s)", async mode => {
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "acknowledged", sessionId: "src" });
  const state = useChatStore.getState();
  const editDraft = () => {
    state.setDraft(key, "新草稿");
    state.setComposerAttachments(key, { ...EMPTY_ATTACHMENTS, images: ["new.png"] });
  };
  await act(async () => {
    await state.send("未发出 🙂", ["failed.png"]);
    if (mode === "editing") editDraft();
    handleEngineEvents([{
      engine: "codex", sessionId: "src", runId: "acknowledged", seq: 1, kind: "error",
      data: "CCGUI_CODEX_PROVIDER_CONFLICT:" + JSON.stringify({ ...channel, requiredProvider: "custom" }),
    }], engineDeps());
    if (mode === "edited-later") editDraft();
  });
  const before = useChatStore.getState();
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
    sessionId: "src", prompt: "未发出 🙂", imagePaths: ["failed.png"], providerId: channel.providerId,
  }));
  expect(before.drafts[key]).toBe(mode === "empty" ? "未发出 🙂" : "新草稿");
  expect(before.composerAttachments[key].images).toEqual([mode === "empty" ? "failed.png" : "new.png"]);
  expect(before.bySession[key].messages).toHaveLength(0);
  expect(before.bySession[key].queue).toEqual(mode === "editing" ? [
    expect.objectContaining({
      text: "未发出 🙂", images: ["failed.png"], computerUse: false, manualOnly: true,
      source: expect.objectContaining({ provider: channel.providerId }),
    }),
    pending,
  ] : [pending]);
  await click("用当前渠道续聊");
  await click("创建分支");
  const after = useChatStore.getState();
  expect(after.drafts["codex/branch"]).toBe(mode === "empty" ? "未发出 🙂" : undefined);
  expect(after.composerAttachments["codex/branch"]?.images).toEqual(mode === "empty" ? ["failed.png"] : undefined);
  expect(ipc.sendMessage).toHaveBeenCalledOnce();
});

it("restores by local run after a history reload without removing an identical saved row", async () => {
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "before-reload", sessionId: "src" });
  await act(async () => {
    await useChatStore.getState().send("重复提问", []);
    const session = useChatStore.getState().bySession[key];
    const history = [{ ...session.messages.at(-1)!, seq: 81 }];
    useChatStore.setState({ bySession: { [key]: { ...session, messages: history } } });
    handleEngineEvents([{
      engine: "codex", sessionId: "src", runId: "before-reload", seq: 1, kind: "error",
      data: "CCGUI_CODEX_PROVIDER_CONFLICT:" + JSON.stringify({ ...channel, requiredProvider: "custom" }),
    }], engineDeps());
  });
  expect(useChatStore.getState().drafts[key]).toBe("重复提问");
  expect(useChatStore.getState().bySession[key].messages).toMatchObject([{ seq: 81, text: "重复提问" }]);
});
