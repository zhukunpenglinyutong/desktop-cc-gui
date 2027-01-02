import "../components/timeline-test-harness";
import { engineDeps, resetStore } from "../chat-store-test-fixture";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it } from "vitest";
import i18n from "@/lib/i18n";
import { MessageRow } from "../components/TimelineMessage";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents } from "./engine-events";
import { EMPTY_SESSION } from "./stream";

const initialLanguage = i18n.language;

afterEach(async () => {
  resetStore();
  await i18n.changeLanguage(initialLanguage);
});

it.each([["zh", "图片未共享"], ["en", "Image not shared"]])(
  "shows a private image prompt in the open conversation without a local path (%s)",
  async (language, label) => {
    await i18n.changeLanguage(language);
    const tab = { engine: "codex", sessionId: "private-image-" + language, workspacePath: "D:/local-project" };
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const previousFile = tab.workspacePath + "/pasted-images/previous.png";
    useChatStore.setState({
      active: tab, openTabs: [tab], activeEngine: tab.engine,
      bySession: { [key]: {
        ...EMPTY_SESSION, historyLoaded: true,
        messages: [{ role: "user", text: "Earlier", images: [previousFile], seq: 1, ts: null }],
      } },
    });
    const event = { ...tab, runId: tab.sessionId, remoteRequestId: tab.sessionId };
    handleEngineEvents([
      { ...event, seq: 1, kind: "launch", data: {}, remotePrompt: { text: "", images: null, ts: Date.now() } },
      { ...event, seq: 2, kind: "done", data: { usage: null } },
    ], engineDeps());
    const rows = useChatStore.getState().bySession[key].messages;
    expect(rows).toHaveLength(2);
    const message = rows[1];
    expect(message).toMatchObject({ role: "user", text: "", imagesWithheld: true });
    expect(message.images).toBeUndefined();
    expect(JSON.stringify(message)).not.toContain(tab.workspacePath);
    const host = document.createElement("div");
    const root = createRoot(host);
    try {
      await act(async () => {
        root.render(createElement(MessageRow, { message, workspacePath: tab.workspacePath, turnFinal: true }));
      });
      expect(host.querySelector("img")).toBeNull();
      expect(host.innerHTML).not.toContain(tab.workspacePath);
      expect(host.innerHTML).not.toContain("previous.png");
      expect(host.querySelector(".bg-bubble-user")?.textContent).toContain(label);
    } finally {
      await act(async () => root.unmount());
    }
  },
);
