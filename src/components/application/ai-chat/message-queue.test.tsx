import { act } from "react";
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
