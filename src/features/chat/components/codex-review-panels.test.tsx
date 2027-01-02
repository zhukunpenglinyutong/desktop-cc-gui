import "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it } from "vitest";
import i18n from "@/lib/i18n";
import type { Message } from "@/lib/ipc";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";
import { SessionScope } from "../split/session-scope";
import { useChatStore } from "../store";
import { EMPTY_SESSION } from "../store/stream";
import { MessageTimeline } from "./MessageTimeline";

const tab = { engine: "codex", sessionId: "codex-review-process", workspacePath: "/ws" };
const user: Message = { seq: 1, role: "user", text: "检查项目", ts: null };
const read: Message = { seq: 2, role: "tool", text: "Read", result: "已读取配置文件", ts: null };
const answer = (seq: number): Message => ({ seq, role: "assistant", text: "已检查", assistantPhase: "final_answer", ts: null });
let container: HTMLDivElement;
let root: Root;
let preferences: Pick<ReturnType<typeof useChatStore.getState>, "thinkingAutoCollapse" | "thinkingDefaultCollapsed">;

beforeEach(() => {
  const { thinkingAutoCollapse, thinkingDefaultCollapsed } = useChatStore.getState();
  preferences = { thinkingAutoCollapse, thinkingDefaultCollapsed };
  useChatStore.setState({ thinkingAutoCollapse: true, thinkingDefaultCollapsed: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  useChatStore.setState(preferences);
});

async function render(messages: Message[], streaming: boolean) {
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
}

function header() {
  return container.querySelector<HTMLButtonElement>('[data-index="1"] button[aria-expanded]')!;
}

function button(label: string) {
  return [...container.querySelectorAll("button")].find(el =>
    el.textContent === label || el.getAttribute("aria-label") === label)!;
}

function visibleText() {
  const view = container.cloneNode(true) as HTMLDivElement;
  view.querySelectorAll('[aria-hidden="true"]').forEach(node => node.remove());
  return view.textContent ?? "";
}

it.each(["processNextPage", "processLatestPage"] as const)(
  "lets %s override the restored page after two live tool groups merge",
  async action => {
    await render([user, read], true);
    await act(async () => button(i18n.t("chat.toolCallExpand")).click());
    const messages: Message[] = [
      user, read,
      { seq: 3, role: "assistant", text: "继续搜索", assistantPhase: "commentary", ts: null },
      ...Array.from({ length: 39 }, (_, i) => ({ seq: i + 4, role: "tool", text: "Search", ts: null })),
    ];
    await render(messages, true);
    await render([...messages, answer(43)], false);
    expect(visibleText()).toContain(i18n.t("chat.processPageRange", { start: 1, end: 40, total: 41 }));
    expect(visibleText()).toContain(read.result);
    const requested = button(i18n.t(action === "processNextPage" ? "chat.processNextPage" : "chat.processLatestPage"));
    expect(requested.disabled).toBe(false);
    await act(async () => requested.click());
    expect(visibleText()).toContain(i18n.t("chat.processPageRange", { start: 41, end: 41, total: 41 }));
    expect(visibleText()).not.toContain(read.result);
    await act(async () => button(i18n.t("chat.processPreviousPage")).click());
    expect(visibleText()).toContain(read.result);
  },
);

it("leaves the previous tool group folded when a later text-only turn finishes", async () => {
  const previous = [user, read, answer(3)];
  await render(previous, false);
  expect(header().getAttribute("aria-expanded")).toBe("false");
  const next = [...previous, { ...user, seq: 4, text: "再解释一次" }];
  await render(next, true);
  expect(header().getAttribute("aria-expanded")).toBe("false");
  await render([...next, { ...answer(5), text: "补充说明" }], false);
  expect(header().getAttribute("aria-expanded")).toBe("false");
  expect(visibleText()).toContain("补充说明");
});

it.each([true, false])("keeps a single thought's choice separate from group expansion (close=%s)", async close => {
  const thinking: Message = { seq: 2, role: "thinking", text: "分析文件", ts: null };
  await render([user, thinking], true);
  expect(header().getAttribute("aria-expanded")).toBe("false");
  await act(async () => header().click());
  expect(visibleText()).toContain(thinking.text);
  if (close) await act(async () => header().click());

  const messages = [user, thinking, { seq: 3, role: "tool", text: "Search", ts: null }];
  await render(messages, true);
  expect(header().getAttribute("aria-expanded")).toBe("true");
  expect(visibleText()).toContain("Search");
  expect(visibleText().includes(thinking.text)).toBe(!close);
  await render([...messages, answer(4)], false);
  expect(header().getAttribute("aria-expanded")).toBe("false");
});

it("shows automatic compactions inside the process with no empty copy actions", async () => {
  await render([
    user, read,
    { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "已核对配置", ts: null },
    { ...read, seq: 4, text: "Search" },
    { seq: 5, role: COMPACT_SUMMARY_ROLE, text: "", ts: null },
    { ...read, seq: 6, text: "Write" }, answer(7),
  ], false);
  expect(container.querySelectorAll("[data-process-row]")).toHaveLength(1);
  expect(header().getAttribute("aria-expanded")).toBe("false");
  expect(header().textContent).toContain(i18n.t("chat.toolCalls", { count: 3 }));
  expect(header().textContent).toContain(i18n.t("chat.compactionCount", { count: 2 }));
  expect(visibleText()).not.toContain("已核对配置");
  expect(visibleText()).toContain("已检查");
  await act(async () => header().click());
  expect(visibleText()).toContain("已核对配置");
  expect(visibleText()).toContain(i18n.t("chat.compactedContext"));
  const marker = container.querySelector('[data-process-item-index="3"]')!;
  expect(marker.textContent).toContain(i18n.t("chat.compactedContext"));
  expect(marker.querySelector("button")).toBeNull();
});
