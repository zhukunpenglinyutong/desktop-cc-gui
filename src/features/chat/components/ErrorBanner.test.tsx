import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ErrorBanner } from "./ErrorBanner";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const onDismiss = vi.fn();

async function render(message: string | null, tone?: "error" | "warning") {
  await act(async () => {
    root.render(<ErrorBanner tone={tone} message={message} onDismiss={onDismiss} />);
  });
}

beforeEach(async () => {
  vi.useFakeTimers();
  onDismiss.mockClear();
  await i18n.changeLanguage("zh");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

describe("ErrorBanner", () => {
  it("keeps warning status accessible and pauses for keyboard focus", async () => {
    await render("Image compressed", "warning");
    expect(container.querySelector('[role="alert"]')).toBeNull();
    const banner = container.querySelector('[role="status"]')!;
    const text = banner.querySelector("span")!;
    await act(async () => vi.advanceTimersByTime(4_000));
    await act(async () => text.focus());
    await act(async () => vi.advanceTimersByTime(30_000));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => text.blur());
    await act(async () => vi.advanceTimersByTime(5_999));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTime(1));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("keeps the full upstream status and JSON available for copying", async () => {
    const raw = '400: {"error":{"message":"请求失败","code":"bad_input"},"id":"example"}';
    await render(raw);
    expect(container.querySelector('[role="alert"] span')?.textContent).toBe(raw);
  });

  it("dismisses after ten seconds of unpaused display", async () => {
    await render("Something failed");
    await act(async () => vi.advanceTimersByTime(9_999));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTime(1));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("pauses while hovered and resumes with the remaining time", async () => {
    await render("Something failed");
    const banner = container.querySelector('[role="alert"]')!;
    await act(async () => vi.advanceTimersByTime(4_000));
    await act(async () => banner.dispatchEvent(new MouseEvent("pointerover", { bubbles: true })));
    await act(async () => vi.advanceTimersByTime(30_000));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => banner.dispatchEvent(new MouseEvent("pointerout", { bubbles: true })));
    await act(async () => vi.advanceTimersByTime(5_999));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTime(1));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("keeps a pending recovery dialog alive beyond the banner timeout", async () => {
    const action = { label: "Recover", onClick: vi.fn(), pending: true };
    await act(async () => {
      root.render(<ErrorBanner message="Conflict" action={action} onDismiss={onDismiss} />);
    });
    await act(async () => vi.advanceTimersByTime(30_000));
    expect(onDismiss).not.toHaveBeenCalled();
    await render("Conflict");
    await act(async () => vi.advanceTimersByTime(10_000));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("restarts the timeout when the error message changes", async () => {
    await render("First error");
    await act(async () => vi.advanceTimersByTime(8_000));
    await render("Second error");
    await act(async () => vi.advanceTimersByTime(9_999));
    expect(onDismiss).not.toHaveBeenCalled();
    await act(async () => vi.advanceTimersByTime(1));
    expect(onDismiss).toHaveBeenCalledOnce();
  });
});
