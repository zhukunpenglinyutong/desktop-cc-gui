import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ComposerPickerMenu, PickerOption, type ComposerPickerMenuHandle } from "./composer-picker-menu";

const menuRef: { current: ComposerPickerMenuHandle | null } = { current: null };
const onSelect = vi.fn();
const onClose = vi.fn();
let host: HTMLDivElement;
let root: Root;

function render(scope: string, items: string[], loading = false) {
  act(() => root.render(
    <ComposerPickerMenu
      left={0}
      width="w-80"
      ariaLabel="commands"
      scope={scope}
      menuRef={menuRef}
      loading={loading}
      loadingText="loading"
      emptyText="empty"
      items={items}
      rowKey={(value) => value}
      groupHeaderAt={(_, index) => index === 1 ? "section" : null}
      renderRow={(value, index, active, handlers) => (
        <PickerOption
          active={active}
          onSelect={() => handlers.onSelect(value)}
          onHover={() => handlers.onHover(index)}
        >
          {value}
        </PickerOption>
      )}
      onSelect={onSelect}
      onClose={onClose}
    />,
  ));
}

function key(value: string, consumed = true) {
  act(() => { expect(menuRef.current?.handleKey(value)).toBe(consumed); });
}

function highlighted() {
  return host.querySelector('[data-active="true"]')?.textContent;
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  Element.prototype.scrollIntoView ??= () => {};
  vi.clearAllMocks();
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

describe("composer picker cursor", () => {
  it("wraps across group headers, clamps to shorter results and resets for a new root", () => {
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    render("ws/a", ["A", "B", "C"]);
    expect(highlighted()).toBe("A");
    key("ArrowUp");
    expect(highlighted()).toBe("C");
    key("ArrowDown");
    expect(highlighted()).toBe("A");
    key("ArrowUp");
    render("ws/a", ["A", "B"]);
    expect(highlighted()).toBe("B");
    key("Tab");
    expect(onSelect).toHaveBeenCalledExactlyOnceWith("B");
    render("other/a", ["A", "B"]);
    expect(highlighted()).toBe("A");
    key("Enter");
    expect(onSelect).toHaveBeenLastCalledWith("A");
    expect(scroll).toHaveBeenLastCalledWith({ block: "nearest" });
  });

  it("keeps arrows while empty, delegates confirmation and releases the handle on close", () => {
    render("ws", [], true);
    expect(host.textContent).toBe("loading");
    key("ArrowDown");
    render("ws", []);
    expect(host.textContent).toBe("empty");
    key("ArrowUp");
    key("Enter", false);
    key("Tab", false);
    expect(onSelect).not.toHaveBeenCalled();
    key("Escape");
    expect(onClose).toHaveBeenCalledTimes(1);
    act(() => root.render(null));
    expect(menuRef.current).toBeNull();
  });
});
