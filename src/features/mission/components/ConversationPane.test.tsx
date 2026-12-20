import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { resetMissionStore, useMissionStore } from "../store";
import { ConversationPane } from "./ConversationPane";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const sendMissionMessage = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../ai-orchestrator", () => ({ sendMissionMessage }));

const typeInto = (textarea: HTMLTextAreaElement, value: string) => {
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(
      window.HTMLTextAreaElement.prototype,
      "value",
    )!.set!;
    setter.call(textarea, value);
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

const pressEnter = (textarea: HTMLTextAreaElement, init: KeyboardEventInit) => {
  const event = new KeyboardEvent("keydown", {
    key: "Enter",
    bubbles: true,
    cancelable: true,
    ...init,
  });
  act(() => {
    textarea.dispatchEvent(event);
  });
  return event;
};

// 回归：中文/日文输入法里用 Enter 选字，不能把还没确认的半截消息发给编排 AI。
describe("ConversationPane IME composition", () => {
  let container: HTMLDivElement;
  let root: Root;
  let textarea: HTMLTextAreaElement;

  beforeEach(() => {
    sendMissionMessage.mockClear();
    resetMissionStore();
    act(() => {
      useMissionStore.getState().createFlow();
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    act(() => root.render(<ConversationPane />));
    textarea = container.querySelector("#mission-chat-input") as HTMLTextAreaElement;
    typeInto(textarea, "ni");
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    resetMissionStore();
  });

  it("sends on a plain Enter", () => {
    const event = pressEnter(textarea, {});
    expect(event.defaultPrevented).toBe(true);
    expect(sendMissionMessage).toHaveBeenCalledTimes(1);
  });

  it("does not send on the Enter that confirms an IME candidate (isComposing)", () => {
    const event = pressEnter(textarea, { isComposing: true, keyCode: 229 });
    expect(event.defaultPrevented).toBe(false);
    expect(sendMissionMessage).not.toHaveBeenCalled();
    expect(textarea.value).toBe("ni");
  });

  it("does not send when only keyCode 229 is set (Safari, isComposing already false)", () => {
    const event = pressEnter(textarea, { isComposing: false, keyCode: 229 });
    expect(event.defaultPrevented).toBe(false);
    expect(sendMissionMessage).not.toHaveBeenCalled();
  });
});
