import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { clearPromptHistory, getPromptHistory, recordPrompt } from "@/features/chat/prompt-history";
import i18n from "@/lib/i18n";
import { PromptHistoryManager } from "./PromptHistorySettings";

it("updates prompt history live, removes one entry and leaves the remainder when clear is cancelled", async () => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const button = (key: string) => [...document.querySelectorAll("button")].find((btn) => btn.textContent === i18n.t(key))!;
  clearPromptHistory();
  try {
    await act(async () => root.render(<PromptHistoryManager />));
    act(() => container.querySelector("button")!.click());
    act(() => {
      recordPrompt("A");
      recordPrompt("B");
      recordPrompt("A");
    });
    expect(container.textContent).toContain("[2]A");
    act(() => container.querySelector<HTMLButtonElement>('button[aria-label="' + i18n.t("settings.promptHistoryDelete") + '"]')!.click());
    expect(getPromptHistory()).toEqual(["B"]);
    await act(async () => button("settings.promptHistoryClearAll").click());
    await act(async () => button("common.cancel").click());
    expect(getPromptHistory()).toEqual(["B"]);
  } finally {
    act(() => root.unmount());
    clearPromptHistory();
    container.remove();
  }
});
