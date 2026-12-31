import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { MessageQueue } from "./message-queue";

// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const QUEUE = [
  { id: "q-1", text: "第一条", images: [], queuedAt: 0 },
  { id: "q-2", text: "第二条", images: [], queuedAt: 1 },
];

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function render(props: Partial<Parameters<typeof MessageQueue>[0]> = {}) {
  return act(async () => {
    root.render(
      <MessageQueue queue={QUEUE} onRemove={() => {}} {...props} />,
    );
  });
}

describe("MessageQueue", () => {
  it("labels computer-use tasks and lets the user toggle conversion without losing the edited text", async () => {
    const onEdit = vi.fn();
    const onFinishEdit = vi.fn();
    const task = { ...QUEUE[0], computerUse: true, images: ["a.png", "b.png"] };
    const type = i18n.t("chat.queueComputerUse");
    const images = i18n.t("chat.queueImages", { count: 2 });
    await render({ queue: [task], onEdit, onFinishEdit });
    expect(container.textContent).toContain(type);
    expect(container.querySelector(`[title="${images}"]`)).not.toBeNull();
    expect(container.querySelector("input[type=checkbox]")).toBeNull();

    const editing = { ...task, editText: "对比两张截图" };
    await render({ queue: [editing], onEdit, onFinishEdit });
    const checkbox = () => container.querySelector<HTMLInputElement>("input[type=checkbox]")!;
    expect(checkbox().labels?.[0].textContent).toContain(i18n.t("chat.queueConvert"));
    expect(checkbox().checked).toBe(false);
    expect(container.textContent).toContain(type);
    expect(container.textContent).toContain(images);
    await act(async () => checkbox().click());
    expect(onEdit).toHaveBeenCalledWith(task.id, editing.editText, true);

    await render({ queue: [{ ...editing, convertToText: true }], onEdit, onFinishEdit });
    expect(checkbox().checked).toBe(true);
    await act(async () => checkbox().click());
    expect(onEdit).toHaveBeenLastCalledWith(task.id, editing.editText, false);
    expect(onFinishEdit).not.toHaveBeenCalled();
  });

  it("shows no computer-use label or conversion checkbox for a regular message containing a command", async () => {
    const item = { ...QUEUE[0], text: "/ccgui-cua 查看截图" };
    await render({ queue: [item] });
    expect(container.textContent).toContain(item.text);
    expect(container.textContent).not.toContain(i18n.t("chat.queueComputerUse"));

    await render({ queue: [{ ...item, editText: item.text }], onEdit: vi.fn(), onFinishEdit: vi.fn() });
    expect(container.querySelector("textarea")!.value).toBe(item.text);
    expect(container.textContent).not.toContain(i18n.t("chat.queueComputerUse"));
    expect(container.querySelector("input[type=checkbox]")).toBeNull();
  });

  it("keeps the computer-use label outside truncated text on a paused row", async () => {
    const task = { ...QUEUE[0], text: "很长的排队消息".repeat(80), manualOnly: true, computerUse: true };
    await render({ queue: [task] });
    const label = [...container.querySelectorAll("*")].find(node =>
      node.textContent?.trim() === i18n.t("chat.queueComputerUse"));
    expect(label).toBeDefined();
    expect(label!.closest(".truncate")).toBeNull();
    const status = container.querySelector('[role="status"]');
    expect(status?.textContent).toContain(i18n.t("chat.queuePaused"));
    expect(status!.closest(".truncate")).toBeNull();
    expect(container.textContent).toContain(i18n.t("chat.queuePaused"));
  });

  it("edits full multiline text and keeps Enter available for newlines", async () => {
    const onEdit = vi.fn();
    const onFinishEdit = vi.fn();
    const item = { ...QUEUE[0], text: "第一段\n" + "内容".repeat(90) };
    await render({ queue: [item], onEdit, onFinishEdit });
    await act(async () => container.querySelector<HTMLButtonElement>("[aria-label='编辑排队消息']")!.click());
    expect(onEdit).toHaveBeenCalledWith(item.id, item.text);
    await render({ queue: [{ ...item, editText: item.text, waitingForEdit: true }], onEdit, onFinishEdit });
    const editor = container.querySelector("textarea")!;
    expect(editor.value).toBe(item.text);
    expect(container.querySelector("[role=status]")).not.toBeNull();
    const press = (key: string, ctrlKey = false) => editor.dispatchEvent(
      new KeyboardEvent("keydown", { bubbles: true, key, ctrlKey }),
    );
    press("Enter");
    expect(onFinishEdit).not.toHaveBeenCalled();
    press("Enter", true);
    expect(onFinishEdit).toHaveBeenCalledWith(item.id, true);
    press("Escape");
    expect(onFinishEdit).toHaveBeenLastCalledWith(item.id, false);
  });

  it.each(["ctrlKey", "metaKey"] as const)("lets application shortcuts with %s reach the window", async modifier => {
    const onFinishEdit = vi.fn();
    const item = { ...QUEUE[0], editText: "正在编辑" };
    await render({ queue: [item], onEdit: vi.fn(), onFinishEdit });
    const editor = container.querySelector("textarea")!;
    const received: string[] = [];
    const observe = (event: KeyboardEvent) => {
      if (!event.defaultPrevented) received.push(event.key);
    };
    window.addEventListener("keydown", observe);
    try {
      const press = (key: string) => editor.dispatchEvent(new KeyboardEvent("keydown", {
        key, [modifier]: key !== "Escape", bubbles: true, cancelable: true,
      }));
      const shortcuts = ["f", "k", "n", "w"];
      shortcuts.forEach(press);
      expect(onFinishEdit).not.toHaveBeenCalled();
      press("Enter");
      press("Escape");
      expect(onFinishEdit.mock.calls).toEqual([[item.id, true], [item.id, false]]);
      expect(received).toEqual(shortcuts);
    } finally {
      window.removeEventListener("keydown", observe);
    }
  });

  it("saves the committed composition when the IME omits the final input event", async () => {
    const saved = vi.fn();
    function EditingQueue() {
      const [text, setText] = useState("打开");
      return (
        <MessageQueue
          queue={[{ ...QUEUE[0], editText: text }]}
          onRemove={() => {}}
          onEdit={(_, value) => setText(value)}
          onFinishEdit={(id, save) => { if (save) saved(id, text); }}
        />
      );
    }
    await act(async () => root.render(<EditingQueue />));
    const editor = container.querySelector("textarea")!;
    await act(async () => {
      editor.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
      const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
      setValue.call(editor, "打开jisuanqi");
      editor.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
    });
    expect(editor.value).toBe("打开jisuanqi");
    await act(async () => {
      editor.value = "打开计算器";
      editor.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "计算器" }));
    });
    expect(saved).not.toHaveBeenCalled();
    const save = [...container.querySelectorAll("button")].find(button => button.textContent === i18n.t("common.save"));
    await act(async () => save!.click());
    expect(saved).toHaveBeenCalledExactlyOnceWith(QUEUE[0].id, "打开计算器");
  });

  it.each([
    { key: "Escape", ctrlKey: false, metaKey: false },
    { key: "Enter", ctrlKey: true, metaKey: false },
    { key: "Enter", ctrlKey: false, metaKey: true },
  ])("ignores IME candidate keys ($key, ctrl=$ctrlKey, meta=$metaKey) until a separate save", async shortcut => {
    const onFinishEdit = vi.fn();
    const head = { ...QUEUE[0], editText: "选字", waitingForEdit: true };
    await render({ queue: [head, QUEUE[1]], onEdit: vi.fn(), onFinishEdit });
    const editor = container.querySelector("textarea")!;
    const press = (init: KeyboardEventInit) => {
      editor.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, ...init }));
    };

    await act(async () => {
      press({ ...shortcut, isComposing: true });
      editor.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
      press({ ...shortcut, isComposing: false });
      editor.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "字" }));
      press({ ...shortcut, isComposing: false, keyCode: 229 });
    });
    expect(onFinishEdit).not.toHaveBeenCalled();

    await act(async () => press({ key: "Enter", ctrlKey: true, keyCode: 13 }));
    expect(onFinishEdit).toHaveBeenCalledTimes(1);
    expect(onFinishEdit).toHaveBeenCalledWith(head.id, true);
  });

  it("shows the manual send prompt when a tab reopens with a message waiting for edits", async () => {
    const head = { ...QUEUE[0], editText: "编辑中的草稿", waitingForEdit: true };
    const handlers = { onEdit: vi.fn(), onFinishEdit: vi.fn() };
    await render({ queue: [head], ...handlers });
    expect(container.textContent).toContain(i18n.t("chat.queueWaiting"));

    await act(async () => root.render(null));
    await render({ queue: [{ ...head, manualOnly: true }], ...handlers });
    expect(container.querySelector("textarea")?.value).toBe(head.editText);
    expect(container.textContent).toContain(i18n.t("chat.queuePaused"));
    expect(container.textContent).not.toContain(i18n.t("chat.queueWaiting"));
  });

  it("shows how to resume a paused message and sends only on an explicit click", async () => {
    const onSendNow = vi.fn();
    const paused = { ...QUEUE[0], manualOnly: true };
    await render({ queue: [paused], onSendNow });
    expect(container.textContent).toContain(i18n.t("chat.queuePaused"));
    expect(onSendNow).not.toHaveBeenCalled();
    const send = container.querySelector<HTMLButtonElement>("button[aria-label='发送']")!;
    expect(send.title).toBe(i18n.t("chat.queueSendNow"));
    expect(i18n.t("chat.queuePaused")).toContain(send.title);
    await act(async () => send.click());
    expect(onSendNow).toHaveBeenCalledTimes(1);
    expect(onSendNow).toHaveBeenCalledWith(paused.id);
  });

  it("offers send-now per row and reports the row it belongs to", async () => {
    const onSendNow = vi.fn();
    await render({ onSendNow });

    const rows = [...container.querySelectorAll("button[aria-label='发送']")];
    expect(rows).toHaveLength(2);

    // Newest first: the top row is the second message.
    await act(async () => {
      rows[0].dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onSendNow).toHaveBeenCalledWith("q-2");
  });

  it("moves a row one step in the direction its arrow names", async () => {
    const onMove = vi.fn();
    await render({ onMove });

    const up = [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='上移']")];
    const down = [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='下移']")];
    expect(up).toHaveLength(2);
    expect(down).toHaveLength(2);

    // Newest first: the top row cannot go up, the bottom row cannot go down.
    expect(up[0].disabled).toBe(true);
    expect(down[0].disabled).toBe(false);
    expect(up[1].disabled).toBe(false);
    expect(down[1].disabled).toBe(true);

    await act(async () => {
      down[0].dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onMove).toHaveBeenCalledWith("q-2", "down");

    await act(async () => {
      up[1].dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onMove).toHaveBeenLastCalledWith("q-1", "up");
  });

  it("leaves the reorder arrows out when a single message is queued", async () => {
    await render({ onMove: () => {}, queue: [QUEUE[0]] });

    expect(container.querySelectorAll("button[aria-label='上移']")).toHaveLength(0);
    expect(container.querySelectorAll("button[aria-label='下移']")).toHaveLength(0);
  });

  it("leaves the row actions out when the caller cannot send now", async () => {
    await render();

    expect(container.querySelectorAll("button[aria-label='发送']")).toHaveLength(0);
    expect(container.querySelectorAll("button[aria-label='移出队列']")).toHaveLength(2);
  });
});
