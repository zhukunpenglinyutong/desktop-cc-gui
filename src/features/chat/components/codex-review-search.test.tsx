import { ResizeObserverStub, searchHarness } from "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { Message } from "@/lib/ipc";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";
import { SessionScope } from "../split/session-scope";
import { EMPTY_SESSION } from "../store/stream";
import { MessageTimeline } from "./MessageTimeline";

const tab = { engine: "codex", sessionId: "search-review", workspacePath: "/ws" };
let container: HTMLDivElement;
let root: Root;

class TestHighlight {
  priority = 0;
  ranges: Range[];
  constructor(...ranges: Range[]) {
    this.ranges = ranges;
  }
}
const highlights = new Map<string, TestHighlight>();
const current = () => highlights.get("ccgui-chat-search-current")?.ranges ?? [];
const others = () => highlights.get("ccgui-chat-search")?.ranges ?? [];
const lastScroll = () => searchHarness.scrollMatchIntoView.mock.calls.at(-1)?.[1] as Range | undefined;

beforeEach(() => {
  searchHarness.scrollMatchIntoView.mockClear();
  highlights.clear();
  vi.stubGlobal("CSS", { highlights });
  vi.stubGlobal("Highlight", TestHighlight);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.stubGlobal("ResizeObserver", ResizeObserverStub);
  vi.stubGlobal("IntersectionObserver", ResizeObserverStub);
});

async function paint() {
  await act(async () => {
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
  });
}

async function search(messages: Message[], query: string) {
  await act(async () => {
    root.render(
      <SessionScope session={tab}>
        <MessageTimeline
          session={{ ...EMPTY_SESSION, messages }}
          streaming={false}
          onLoadEarlier={() => {}}
          workspacePath={tab.workspacePath}
        />
      </SessionScope>,
    );
  });
  await act(async () => searchHarness.handlers.get("chatSearch")!());
  const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, query);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await paint();
}

const user = { seq: 1, role: "user", text: "检查文件", ts: null };
const answer: Message = { seq: 4, role: "assistant", assistantPhase: "final_answer", text: "已完成", ts: null };

it.each(["commentary", "context_summary", COMPACT_SUMMARY_ROLE, "formatted commentary"])(
  "scrolls to the second visible occurrence of a word in %s",
  async kind => {
    const formatted = kind === "formatted commentary";
    const text = formatted ? "第一处 needle，再检查第二处 **needle**。" : "第一处 needle，再检查第二处 needle。";
    const body: Message = kind === "commentary" || formatted
      ? { seq: 2, role: "assistant", assistantPhase: "commentary", text, ts: null }
      : { seq: 2, role: kind, text, ts: null };
    const messages = kind === COMPACT_SUMMARY_ROLE
      ? [{ ...user, text: "/compact" }, { ...body, compactCommandSeq: 1 }, answer]
      : [user, body, { seq: 3, role: "tool", text: "Read", ts: null }, answer];

    await search(messages, "needle");
    expect(container.textContent).toContain("1/2");
    searchHarness.scrollMatchIntoView.mockClear();
    const next = container.querySelector<HTMLButtonElement>(
      'button[aria-label="' + i18n.t("files.editorSearch.nextMatch") + '"]',
    )!;
    await act(async () => next.click());
    await paint();
    expect(container.textContent).toContain("2/2");
    expect(current().map(String)).toEqual(["needle"]);
    expect(others().map(String)).toEqual(["needle"]);
    expect(lastScroll()?.toString()).toBe("needle");
    if (formatted) {
      expect(lastScroll()?.startContainer.parentElement?.closest("strong")?.textContent).toBe("needle");
    } else {
      expect(lastScroll()?.startOffset).toBe(text.lastIndexOf("needle"));
    }
  },
);

it("excludes hidden memory details from the visible reply's match count and scroll range", async () => {
  const citation = "<oai-mem-citation><citation_entries>MEMORY.md:2-4|note=[来源]</citation_entries></oai-mem-citation>";
  await search([user, { ...answer, text: "读取 MEMORY.md 后继续。\n\n" + citation }], "MEMORY.md");
  expect(container.textContent).toContain("1/1");
  expect(current().map(String)).toEqual(["MEMORY.md"]);
  expect(others()).toEqual([]);
  expect(lastScroll()?.toString()).toBe("MEMORY.md");
  expect(lastScroll()?.startContainer.parentElement?.closest('[aria-hidden="true"]')).toBeNull();
});

it("reveals each automatic summary on its own page without counting citation notes", async () => {
  const messages: Message[] = [user];
  for (let i = 0; i < 90; i++) {
    const seq = i + 2;
    if (i === 2 || i === 85) {
      messages.push({
        seq, role: COMPACT_SUMMARY_ROLE, text: "检查记录 needle", ts: null,
        memoryCitation: { entries: [{ path: "notes.md", lineStart: 1, lineEnd: 2, note: "needle" }], threadIds: [] },
      });
    } else messages.push({ seq, role: "tool", text: "Read", ts: null });
  }
  await search([...messages, { ...answer, seq: 92 }], "needle");
  expect(container.querySelectorAll("[data-process-row]")).toHaveLength(1);
  expect(container.textContent).toContain("1/2");
  expect(current().map(String)).toEqual(["needle"]);
  expect(container.querySelector('[data-process-text="2"]')?.textContent).toContain("检查记录");
  const button = container.querySelector<HTMLButtonElement>(
    'button[aria-label="' + i18n.t("files.editorSearch.nextMatch") + '"]',
  )!;
  await act(async () => button.click());
  await paint();
  expect(container.textContent).toContain("2/2");
  expect(current().map(String)).toEqual(["needle"]);
  expect(container.querySelector('[data-process-text="85"]')?.textContent).toContain("检查记录");
  expect(container.querySelector('[data-process-text="2"]')).toBeNull();
});
