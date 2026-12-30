import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  terminalOpen: vi.fn().mockResolvedValue({
    instanceId: "opened-1", host: { platform: "windows", shellPath: "cmd.exe" },
  }),
  terminalWrite: vi.fn().mockResolvedValue(undefined),
  terminalClose: vi.fn().mockResolvedValue(undefined),
  terminalResize: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("@/lib/ipc", () => ({ ipc: mocks }));
vi.mock("@/lib/events", () => ({
  listenTerminalOutput: vi.fn().mockResolvedValue(() => {}),
}));

import i18n from "@/lib/i18n";
import {
  LAUNCH_SCRIPT_ACTION_ID,
  LAUNCH_SCRIPT_PIN_MIGRATION_KEY,
  writePinnedIds,
} from "@/features/open-app/open-app";
import { LaunchScriptActions } from "./LaunchScriptActions";
import { runLaunchScript } from "./run";
import {
  readLaunchScripts,
  requestLaunchScriptEditor,
  writeLaunchScripts,
} from "./launch-script";
import { useTerminalStore } from "@/features/terminal/store";
import { getOpenedTerminal, sendTerminalInput } from "@/features/terminal/sessions";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const WORKSPACE = "/workspace";

function buttonByText(text: string): HTMLButtonElement | null {
  return (
    [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes(text),
    ) ?? null
  );
}

function buttonByLabel(label: string): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
}

function theTextarea(): HTMLTextAreaElement {
  const el = document.querySelector<HTMLTextAreaElement>("textarea");
  if (!el) throw new Error("expected a textarea in the dialog");
  return el;
}

/** Type into a controlled textarea the way React sees it (native setter +
 *  bubbling input event). */
function typeInto(input: HTMLTextAreaElement | HTMLInputElement, value: string) {
  const proto = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement;
  Object.getOwnPropertyDescriptor(proto.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function rightClick(el: HTMLElement) {
  el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
}

describe("LaunchScriptActions", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    useTerminalStore.setState({ open: false, tabsByWorkspace: {}, activeByWorkspace: {} });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    document.body.querySelectorAll("[data-react-aria-top-layer]").forEach((node) => node.remove());
  });

  async function render() {
    await act(async () => {
      root.render(<LaunchScriptActions workspacePath={WORKSPACE} />);
    });
  }

  it("opens the editor when no script is set and saving persists the script", async () => {
    await render();

    const trigger = buttonByLabel("设置启动脚本");
    expect(trigger).toBeTruthy();
    await act(async () => {
      trigger!.click();
    });

    // Dialog titled 启动脚本 with the placeholder textarea.
    expect(document.body.textContent).toContain("启动脚本");
    expect(theTextarea().placeholder).toBe("例如 npm run dev");
    // The optional label field is available at initial creation too.
    expect(document.querySelector("input")).toBeTruthy();

    await act(async () => {
      typeInto(theTextarea(), "npm run dev");
    });
    await act(async () => {
      buttonByText("保存")!.click();
    });

    const entries = readLaunchScripts(WORKSPACE);
    expect(entries).toHaveLength(1);
    expect(entries[0].script).toBe("npm run dev");
    // Dialog closed; trigger now runs the script.
    expect(document.querySelector("textarea")).toBeNull();
    expect(buttonByLabel("运行启动脚本")).toBeTruthy();
  });

  it("shows a rejected terminal write in the editor without changing the script", async () => {
    const entries = [{ id: "e1", label: "Start", script: "npm run dev" }];
    writeLaunchScripts(WORKSPACE, entries);
    mocks.terminalWrite.mockRejectedValueOnce(new Error("write denied"));
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    expect(theTextarea().value).toBe(entries[0].script);
    expect(document.body.textContent).toContain("write denied");
    await act(async () => buttonByText("取消")!.click());
    expect(readLaunchScripts(WORKSPACE)).toEqual([{ ...entries[0], shell: "legacyCmd" }]);
  });

  it("does not reset a newer draft when an older run reports a late failure", async () => {
    const pending = Promise.withResolvers<void>();
    mocks.terminalWrite.mockReturnValueOnce(pending.promise);
    writeLaunchScripts(WORKSPACE, [{ id: "e1", label: "Start", script: "npm run dev" }]);
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    await act(async () => rightClick(buttonByLabel("运行启动脚本")!));
    await act(async () => typeInto(theTextarea(), "npm run check"));
    await act(async () => pending.reject(new Error("previous request")));
    expect(theTextarea().value).toBe("npm run check");
    expect(document.body.textContent).not.toContain("previous request");
  });

  it("uses the latest stored list when the menu opens an editor and preserves other scripts", async () => {
    await render();
    const entries = [
      { id: "e1", label: "Start", script: "npm run dev" },
      { id: "e2", label: "Check", script: "npm run test" },
    ];
    writeLaunchScripts(WORKSPACE, entries);
    await act(async () => requestLaunchScriptEditor());
    expect(theTextarea().value).toBe(entries[0].script);
    await act(async () => typeInto(theTextarea(), "npm start"));
    await act(async () => buttonByText("保存")!.click());
    expect(readLaunchScripts(WORKSPACE)).toEqual([
      { ...entries[0], script: "npm start", shell: "legacyCmd" },
      { ...entries[1], shell: "legacyCmd" },
    ]);
    expect(mocks.terminalOpen).not.toHaveBeenCalled();
  });

  it("does not send a startup command when its tab closed during terminal open", async () => {
    const pending = Promise.withResolvers<{ instanceId: string; host: null }>();
    mocks.terminalOpen.mockReturnValueOnce(pending.promise);
    writeLaunchScripts(WORKSPACE, [{ id: "fixture", label: "", script: "fixture" }]);
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    const id = useTerminalStore.getState().activeByWorkspace[WORKSPACE];
    act(() => useTerminalStore.getState().closeTab(WORKSPACE, id));
    await act(async () => pending.resolve({ instanceId: "late", host: null }));
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
    expect(mocks.terminalClose).toHaveBeenLastCalledWith(id);
  });

  it("runs the saved script in a restarted dedicated terminal tab", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "e1", label: "", script: "npm run dev" }]);
    await render();

    await act(async () => {
      buttonByLabel("运行启动脚本")!.click();
    });

    expect(mocks.terminalOpen).toHaveBeenCalledTimes(1);
    const openArgs = mocks.terminalOpen.mock.calls[0][0];
    expect(openArgs.cwd).toBe(WORKSPACE);
    expect(openArgs.purpose).toBe("legacyCmd");
    expect(mocks.terminalWrite).toHaveBeenCalledWith(openArgs.id, "npm run dev\r", "opened-1");
    // Dock opened with the launch tab active.
    const state = useTerminalStore.getState();
    expect(state.open).toBe(true);
    expect(state.activeByWorkspace[WORKSPACE]).toBe(openArgs.id);

    // Second run reuses the same tab and restarts the session.
    await act(async () => {
      buttonByLabel("运行启动脚本")!.click();
    });
    expect(mocks.terminalClose).toHaveBeenCalledWith(openArgs.id);
    expect(mocks.terminalOpen).toHaveBeenCalledTimes(2);
    expect(mocks.terminalOpen.mock.calls[1][0].id).toBe(openArgs.id);
    expect(mocks.terminalOpen.mock.calls[1][0].purpose).toBe("legacyCmd");
    expect(useTerminalStore.getState().tabsByWorkspace[WORKSPACE]).toHaveLength(1);
  });

  it("retains cmd semantics for old scripts when saving a new default-shell entry", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "old", label: "", script: "echo %CD%" }]);
    await render();
    await act(async () => rightClick(buttonByLabel("运行启动脚本")!));
    await act(async () => buttonByText("新建")!.click());
    await act(async () => {
      typeInto(document.querySelectorAll("input")[1], "New");
      typeInto(document.querySelectorAll("textarea")[1], "echo $PWD");
    });
    await act(async () => buttonByText("创建")!.click());
    await act(async () => root.unmount());
    root = createRoot(container);
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    expect(mocks.terminalOpen.mock.calls[0][0].purpose).toBe("legacyCmd");
    expect(mocks.terminalWrite.mock.calls[0][1]).toBe("echo %CD%\r");
    await act(async () => buttonByLabel("New")!.click());
    expect(mocks.terminalOpen.mock.calls[1][0].purpose).toBe("interactive");
    expect(useTerminalStore.getState().tabsByWorkspace[WORKSPACE].map((tab) => tab.purpose))
      .toEqual(["legacyCmd", "interactive"]);
    expect(mocks.terminalWrite.mock.calls[1][1]).toBe("echo $PWD\r");
  });

  it("keeps the localized spawn failure visible when opening the editor", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "old", label: "", script: "echo %CD%" }]);
    mocks.terminalOpen.mockRejectedValueOnce(new Error("TERMINAL_SPAWN_FAILED"));
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    expect(theTextarea().value).toBe("echo %CD%");
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      "无法启动可用的终端，请检查终端设置。",
    );
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
  });

  it("translates a CLI path conflict in the launch editor", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "old", label: "", script: "echo %CD%" }]);
    mocks.terminalOpen.mockRejectedValueOnce("CLI_PATH_CONFLICT");
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      i18n.t("settings.cliUpdateErrors.CLI_PATH_CONFLICT"),
    );
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
  });

  it("does not write into a stale PTY when restart fails", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "old", label: "", script: "echo %CD%" }]);
    await render();
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    mocks.terminalClose.mockRejectedValueOnce(new Error("close failed"));
    await act(async () => buttonByLabel("运行启动脚本")!.click());
    expect(mocks.terminalOpen).toHaveBeenCalledTimes(1);
    expect(mocks.terminalWrite).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[role="alert"]')?.textContent).toContain("close failed");
  });

  it("discards the blocked queue even when close fails and allows a clean explicit retry", async () => {
    const entry = { id: "launch", label: "", script: "echo %CD%" };
    await runLaunchScript(WORKSPACE, entry);
    const id = useTerminalStore.getState().activeByWorkspace[WORKSPACE];
    const first = Promise.withResolvers<void>();
    mocks.terminalWrite.mockClear().mockReturnValueOnce(first.promise);
    const drain = sendTerminalInput(id, "opened-1", "first");
    void sendTerminalInput(id, "opened-1", "queued");
    mocks.terminalClose.mockRejectedValueOnce(new Error("close failed"));
    await expect(runLaunchScript(WORKSPACE, entry)).rejects.toThrow("close failed");
    first.reject(new Error("Terminal session not found"));
    await drain;
    expect(mocks.terminalWrite.mock.calls).toEqual([[id, "first", "opened-1"]]);
    expect(mocks.terminalOpen).toHaveBeenCalledOnce();
    mocks.terminalOpen.mockResolvedValueOnce({ instanceId: "B", host: null });
    await runLaunchScript(WORKSPACE, entry);
    expect(mocks.terminalClose).toHaveBeenCalledTimes(2);
    expect(mocks.terminalWrite.mock.calls).toEqual([
      [id, "first", "opened-1"], [id, "echo %CD%\r", "B"],
    ]);
  });

  it.each(["tab", "workspace"])("never reopens after %s removal during restart", async (removal) => {
    const entry = { id: "launch", label: "", script: "launch" };
    await runLaunchScript(WORKSPACE, entry);
    const id = useTerminalStore.getState().activeByWorkspace[WORKSPACE];
    const closing = Promise.withResolvers<void>();
    mocks.terminalClose.mockReturnValueOnce(closing.promise);
    const run = runLaunchScript(WORKSPACE, entry);
    if (removal === "tab") {
      useTerminalStore.getState().closeTab(WORKSPACE, id);
      closing.resolve();
    } else {
      useTerminalStore.getState().removeWorkspace(WORKSPACE);
      closing.reject(new Error("late close failure"));
    }
    await run;
    expect(mocks.terminalOpen).toHaveBeenCalledOnce();
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
    expect(getOpenedTerminal(id)).toBeUndefined();
  });

  it("submits only one script across simultaneous restarts and preserves legacy CR handling", async () => {
    const entry = { id: "launch", label: "", script: "launch" };
    await runLaunchScript(WORKSPACE, entry);
    const id = useTerminalStore.getState().activeByWorkspace[WORKSPACE];
    const closing = Promise.withResolvers<void>();
    mocks.terminalClose.mockReturnValueOnce(closing.promise);
    mocks.terminalOpen.mockResolvedValueOnce({ instanceId: "B", host: null });
    mocks.terminalWrite.mockClear();
    const first = runLaunchScript(WORKSPACE, { ...entry, script: "one\rtwo\r\nthree\nfour\r\n\r" });
    const second = runLaunchScript(WORKSPACE, { ...entry, script: "duplicate" });
    closing.resolve();
    await Promise.all([first, second]);
    expect(mocks.terminalClose).toHaveBeenCalledExactlyOnceWith(id);
    expect(mocks.terminalOpen).toHaveBeenCalledTimes(2);
    expect(mocks.terminalOpen).toHaveBeenLastCalledWith(expect.objectContaining({ id, purpose: "legacyCmd" }));
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "one\rtwo\rthree\rfour\r", "B");
  });

  it("submits every line of a multiline script to the terminal", async () => {
    writeLaunchScripts(WORKSPACE, [
      { id: "multi", label: "", script: "echo first\r\necho second\n" },
    ]);
    await render();

    await act(async () => {
      buttonByLabel("运行启动脚本")!.click();
    });

    const openArgs = mocks.terminalOpen.mock.calls[0][0];
    expect(mocks.terminalWrite).toHaveBeenCalledWith(
      openArgs.id,
      "echo first\recho second\r",
      "opened-1",
    );
  });

  it("persists the optional label when creating the first script", async () => {
    await render();

    await act(async () => {
      buttonByLabel("设置启动脚本")!.click();
    });

    const labelInput = document.querySelector<HTMLInputElement>("input");
    expect(labelInput).toBeTruthy();
    await act(async () => {
      typeInto(labelInput!, "开发");
      typeInto(theTextarea(), "npm run dev");
    });
    await act(async () => {
      buttonByText("保存")!.click();
    });

    const entries = readLaunchScripts(WORKSPACE);
    expect(entries).toHaveLength(1);
    expect(entries[0]).toMatchObject({ label: "开发", script: "npm run dev" });
    // The labelled primary renders its label pill in the header, like extras.
    expect(buttonByText("开发")).toBeTruthy();
  });

  it("hides the header buttons when unpinned; the menu request still opens the editor", async () => {
    // A stored list without the launch script, with the migration marker set
    // (i.e. the user explicitly unpinned it rather than a pre-pin legacy list).
    localStorage.setItem(LAUNCH_SCRIPT_PIN_MIGRATION_KEY, "1");
    writePinnedIds(["vscode", "terminal"]);
    await render();

    expect(buttonByLabel("设置启动脚本")).toBeNull();

    // The 更多 menu row still reaches the editor while unpinned.
    await act(async () => {
      requestLaunchScriptEditor();
    });
    expect(theTextarea().placeholder).toBe("例如 npm run dev");

    // Re-pinning brings the button back without a remount.
    await act(async () => {
      writePinnedIds(["vscode", "terminal", LAUNCH_SCRIPT_ACTION_ID]);
    });
    expect(buttonByLabel("设置启动脚本")).toBeTruthy();
  });

  it("creates an extra labelled script via the 新建 section", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "e1", label: "", script: "npm run dev" }]);
    await render();

    await act(async () => {
      rightClick(buttonByLabel("运行启动脚本")!);
    });
    await act(async () => {
      buttonByText("新建")!.click();
    });

    // The new-script section adds a label input and its own textarea.
    const textareas = document.querySelectorAll<HTMLTextAreaElement>("textarea");
    expect(textareas).toHaveLength(2);
    // The main editor has its own label input now; the new-script section's
    // is the second one.
    const labelInputs = document.querySelectorAll<HTMLInputElement>("input");
    expect(labelInputs).toHaveLength(2);

    await act(async () => {
      typeInto(labelInputs[1], "测试");
      typeInto(textareas[1], "npm test");
    });
    await act(async () => {
      buttonByText("创建")!.click();
    });

    const entries = readLaunchScripts(WORKSPACE);
    expect(entries).toHaveLength(2);
    expect(entries[1]).toMatchObject({ label: "测试", script: "npm test" });
    // The extra entry renders as a labelled pill in the header.
    expect(buttonByText("测试")).toBeTruthy();
  });

  it("deletes the entry when saved with an empty script", async () => {
    writeLaunchScripts(WORKSPACE, [{ id: "e1", label: "", script: "npm run dev" }]);
    await render();

    await act(async () => {
      rightClick(buttonByLabel("运行启动脚本")!);
    });
    await act(async () => {
      typeInto(theTextarea(), "   ");
    });
    await act(async () => {
      buttonByText("保存")!.click();
    });

    expect(readLaunchScripts(WORKSPACE)).toHaveLength(0);
    expect(buttonByLabel("设置启动脚本")).toBeTruthy();
  });
});
