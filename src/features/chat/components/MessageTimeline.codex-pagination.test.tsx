import "./timeline-test-harness";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import i18n from "@/lib/i18n";
import type { Message } from "@/lib/ipc";
import { SessionScope } from "../split/session-scope";
import { EMPTY_SESSION } from "../store/stream";
import { MessageTimeline } from "./MessageTimeline";

it("keeps the inspected tool result on screen when a completed Codex group spans two pages", async () => {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const tab = { engine: "codex", sessionId: "paged-tools", workspacePath: "/ws" };
  const render = async (messages: Message[], streaming: boolean) => {
    await act(async () => {
      root.render(
        <SessionScope session={tab}>
          <MessageTimeline
            session={{ ...EMPTY_SESSION, messages, streaming }}
            streaming={streaming}
            onLoadEarlier={() => {}}
            workspacePath={tab.workspacePath}
          />
        </SessionScope>,
      );
    });
  };
  const first: Message[] = [
    { seq: 1, role: "user", text: "检查项目", ts: null },
    { seq: 2, role: "tool", text: "Read", ts: null, result: "已读取配置文件" },
  ];
  try {
    await render(first, true);
    const details = container.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t("chat.toolCallExpand")}"]`)!;
    await act(async () => details.click());
    expect(container.textContent).toContain("已读取配置文件");
    const updates: Message[] = [
      ...first,
      { seq: 3, role: "assistant", text: "继续搜索", ts: null, assistantPhase: "commentary" },
      ...Array.from({ length: 39 }, (_, index) => ({ seq: index + 4, role: "tool", text: "Search", ts: null })),
    ];
    await render(updates, true);
    await render([...updates, { seq: 43, role: "assistant", text: "检查完成", ts: null, assistantPhase: "final_answer" }], false);
    expect(container.textContent).toContain(i18n.t("chat.processPageRange", { start: 1, end: 40, total: 41 }));
    expect(container.textContent).toContain("已读取配置文件");
    const open = container.querySelector(`button[aria-label="${i18n.t("chat.toolCallCollapse")}"]`);
    expect(open).toBeTruthy();
    expect(open!.closest('[aria-hidden="true"]')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
