import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { HashRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { useBotStore } from "@/features/bots/bot-store";
import { usePromptStore } from "@/features/prompts/prompt-store";
import { extractText, getCaretOffset, setCaretOffset } from "./file-tags";
import { useMentionIndexStore } from "./mention-files";
import { useSlashCommandStore } from "./slash-commands";
import { useComposerPickers, type ComposerPickers } from "./use-composer-pickers";

let root: Root;
let host: HTMLDivElement;
let field: HTMLDivElement;
let pickers: ComposerPickers;
const emitChange = vi.fn();
const syncTags = vi.fn();

function Harness() {
  const editableRef = useRef<HTMLDivElement>(null);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const lastEmittedRef = useRef("");
  pickers = useComposerPickers({
    editableRef, wrapperRef, lastEmittedRef, emitChange, syncTags, workspacePath: "/ws",
  });
  return <div ref={editableRef} contentEditable />;
}

function typeTrigger(text: string, tail = "") {
  field.textContent = text + tail;
  setCaretOffset(field, text.length);
  act(() => pickers.updateTriggers());
}

function expectSelection(text: string, offset: number) {
  expect(extractText(field)).toBe(text);
  expect(getCaretOffset(field)).toBe(offset);
  expect(emitChange).toHaveBeenCalledTimes(1);
  expect(syncTags).toHaveBeenCalledTimes(1);
  expect([pickers.mention, pickers.slash, pickers.bot, pickers.prompt]).toEqual([null, null, null, null]);
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.clearAllMocks();
  vi.spyOn(useMentionIndexStore.getState(), "ensure").mockResolvedValue(undefined);
  vi.spyOn(useSlashCommandStore.getState(), "ensure").mockResolvedValue(undefined);
  vi.spyOn(usePromptStore.getState(), "ensure").mockResolvedValue(undefined);
  vi.spyOn(useBotStore.getState(), "refresh").mockResolvedValue(undefined);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  act(() => root.render(<HashRouter><Harness /></HashRouter>));
  field = host.firstElementChild as HTMLDivElement;
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

describe("composer picker actions", () => {
  it("clears a previous picker when the toolbar opens slash commands", () => {
    typeTrigger("@文");
    expect(pickers.mention?.query).toBe("文");
    field.textContent = "@文\n/";
    setCaretOffset(field, 4);
    act(() => { expect(pickers.updateSlashTrigger()).toBe(true); });
    expect(pickers.slash?.start).toBe(3);
    expect(pickers.mention).toBeNull();
  });

  it("replaces a mention with one file tag and keeps the following text", () => {
    typeTrigger("😀 @文", "后文");
    act(() => pickers.handleMentionSelect({
      rel: "文.md", key: "文.md", name: "文.md", nameStart: 0, depth: 0, isDir: false,
    }));
    const prefix = "😀 @/ws/文.md ";
    expectSelection(prefix + "后文", prefix.length);
    expect(field.querySelectorAll("[data-mention]")).toHaveLength(1);
  });

  it("inserts a multiline prompt with a literal markup fragment and emoji", () => {
    typeTrigger("摘要 !模板", "\n结尾");
    const content = "一😀\n二<em>测试</em>";
    act(() => pickers.handlePromptSelect({ path: "a", scope: "workspace", content, name: "模板" }));
    expectSelection("摘要 " + content + "\n结尾", "摘要 ".length + content.length);
    expect(field.querySelector("em")).toBeNull();
  });

  it("pins a bot and removes only the trigger", () => {
    typeTrigger("第一行😀\n#助", " 下一步");
    act(() => pickers.handleBotSelect({
      kind: "builtin", name: "助手", description: "", icon: "😀", key: "builtin:assistant",
    }));
    expectSelection("第一行😀\n 下一步", "第一行😀\n".length);
    expect(pickers.selectedBot?.name).toBe("助手");
    act(() => pickers.clearSelectedBot());
  });

  it("rechecks the live caret before replacing a slash command", () => {
    typeTrigger("/a", "\n/b");
    setCaretOffset(field, 5);
    act(() => pickers.handleSlashSelect({ kind: "command", source: "workspace", name: "review" }));
    const expected = "/a\n/review ";
    expectSelection(expected, expected.length);
  });
});
