import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, vi } from "vitest";
import { useBotStore } from "@/features/bots/bot-store";
import i18n from "@/lib/i18n";
import { ProcessDisclosure } from "./ProcessDisclosure";
import type { ProcessItem } from "./timeline-rows";
import { StepRow } from "@/components/application/task-list/task-list";

// The on-disk fallbacks behind the resolver probe through IPC, which has no
// backend under jsdom. The resolver's own nesting/ambiguity rules live in
// file-link-resolution.test.ts; here we only assert the chip wiring, so the
// resolver is a passthrough that records its arguments.
const resolveMock = vi.hoisted(() => vi.fn(async (path: string, _workspace: string) => path));
vi.mock("@/features/chat/file-link-resolution", () => ({ resolveChatFileLink: resolveMock }));

vi.mock("@/components/application/task-list/task-list", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/application/task-list/task-list")>();
  return { ...actual, StepRow: vi.fn(actual.StepRow) };
});

// jsdom reports a reduced-motion preference, which would make every reveal
// publish its text immediately and hide the pacing under test.
vi.mock("motion/react", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useReducedMotion: () => false,
}));

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
let seenTools: Set<string>;

beforeEach(async () => {
  // Keep the language-change listener from opening a real IPC connection.
  vi.spyOn(useBotStore.getState(), "refresh").mockResolvedValue(undefined);
  await i18n.changeLanguage("zh");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  seenTools = new Set();
  vi.mocked(StepRow).mockClear();
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
  vi.restoreAllMocks();
  container.remove();
});

const ITEMS: ProcessItem[] = [
  { type: "thinking", text: "先读文件" },
  {
    type: "tool",
    text: "Read",
    path: "src/a.ts",
    args: { file_path: "src/a.ts", offset: 1, limit: 40 },
  },
  { type: "tool", text: "Grep", path: null },
];


async function render(
  items: ProcessItem[] = ITEMS,
  props: {
    autoExpand?: boolean;
    turnLive?: boolean;
    thinkingAutoCollapse?: boolean;
    thinkingDefaultCollapsed?: boolean;
    searchTarget?: { itemIndex: number; requestKey: string };
    answered?: boolean;
    workspacePath?: string;
  } = {},
) {
  await act(async () => {
    root.render(
      <ProcessDisclosure
        items={items}
        autoExpand={props.autoExpand ?? true}
        // Content tests render the live tail; fold tests pass turnLive explicitly.
        turnLive={props.turnLive ?? true}
        answered={props.answered}
        thinkingAutoCollapse={props.thinkingAutoCollapse}
        thinkingDefaultCollapsed={props.thinkingDefaultCollapsed}
        searchTarget={props.searchTarget}
        processId={1}
        seenTools={seenTools}
        workspacePath={props.workspacePath}
      />,
    );
  });
}

function headerExpanded(): boolean {
  return container.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded") === "true";
}

function tools(count: number): ProcessItem[] {
  return Array.from({ length: count }, (_, index) => ({
    type: "tool",
    text: `工具 ${index} 中文 👨‍👩‍👧‍👦`,
    args: { command: `读取 ${index} 🙂` },
    result: `结果 ${index} ✅`,
  }));
}

async function clickButton(label: string) {
  const button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((element) =>
    element.textContent === label || element.getAttribute("aria-label") === label,
  );
  expect(button, label).toBeTruthy();
  await act(async () => button!.click());
}

export async function remount(items: ProcessItem[], props: Parameters<typeof render>[1]) {
  await act(async () => root.unmount());
  root = createRoot(container);
  await render(items, props);
}

export { resolveMock, container, seenTools, ITEMS, render, headerExpanded, tools, clickButton };
