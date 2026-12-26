import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ComposerEditable } from "@/components/application/ai-chat/composer-editable";
import { RepoItem } from "@/components/application/ai-chat/repo-tree";
import { AiChatSidebar } from "@/components/application/ai-chat/ai-chat-sidebar";
import { MessageRow } from "./components/MessageTimeline";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

describe("chat typography", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal("ResizeObserver", class {
      observe() {}
      disconnect() {}
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  function expectStyle(selector: string, token: string) {
    const node = container.querySelector(selector)!;
    expect(node.classList).toContain(token);
    expect(node.className).not.toMatch(/\b(?:text|leading)-\[|\bfont-(?:normal|medium)\b/);
  }

  it("uses the UI body style in the editable field and user bubble", () => {
    const text = "中文 👋\nsecond line";
    act(() => root.render(
      <>
        <ComposerEditable
          editableRef={createRef()}
          sendShortcut="enter"
          mentionOpen={false} slashOpen={false} botOpen={false} promptOpen={false}
          mentionMenuRef={{ current: null }} slashMenuRef={{ current: null }}
          botMenuRef={{ current: null }} promptMenuRef={{ current: null }}
          completionSuffix="" acceptCompletion={() => null}
          setEditableText={vi.fn()} handleHistoryKeyDown={() => false}
          resetHistoryNavigation={vi.fn()} isComposingRef={{ current: false }}
          setIsComposing={vi.fn()} emitChange={vi.fn()} syncTags={vi.fn()}
          updateTriggers={vi.fn()} disabled={false} manualHeightPx={null}
        />
        <MessageRow
          message={{ role: "user", text, seq: 1, ts: null }}
          workspacePath="/fixture"
          turnFinal={false}
        />
      </>,
    ));
    expectStyle(".composer-editable", "text-body-regular");
    expectStyle(".bg-bubble-user", "text-body-regular");
    expect(container.querySelector(".bg-bubble-user")!.textContent).toBe(text);
  });

  it("removes the collapsed sidebar's duplicate caption strip from keyboard navigation", () => {
    act(() => root.render(<AiChatSidebar width={0} repos={[]} />));
    const sidebar = container.querySelector("aside")!;
    expect(sidebar.hasAttribute("inert")).toBe(true);
    expect(sidebar.querySelector("[data-tauri-drag-region]")).toBeNull();
  });

  it("moves the medium body-2 style with the selected session", () => {
    const repo = {
      label: "chat",
      threads: ["one", "two"].map((id) => ({ id, label: id, time: "1m" })),
    };
    for (const activeThreadId of ["one", "two"]) {
      act(() => root.render(<RepoItem open repo={repo} activeThreadId={activeThreadId} />));
      expectStyle('button[aria-current="page"] span[title]', "text-body-2-medium");
      expectStyle("button:not([aria-current]) span[title]", "text-body-2-regular");
      expect(container.querySelector('button[aria-current="page"]')!.textContent).toBe(activeThreadId);
    }
  });
});
