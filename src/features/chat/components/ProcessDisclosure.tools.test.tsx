import { resolveMock, container, render, clickButton } from "./process-disclosure-fixture";
import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import * as clipboard from "@/lib/clipboard";
import type { ProcessItem } from "./timeline-rows";
import { StepRow } from "@/components/application/task-list/task-list";
import { useFilesStore } from "@/features/files/store";

describe("ProcessDisclosure tool args", () => {
  it("hides args until the tool row is expanded", async () => {
    await render();
    expect(container.textContent).toContain("Read");
    expect(container.textContent).toContain("参数");
    expect(container.querySelector("pre")).toBeNull();

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.querySelector("pre")?.textContent).toContain("file_path");
    expect(container.querySelector("pre")?.textContent).toContain("src/a.ts");
  });

  it("omits the args toggle when a tool has no payload", async () => {
    await render();
    const toggles = [...container.querySelectorAll("button")].filter((el) =>
      el.getAttribute("aria-label")?.includes("工具参数"),
    );
    expect(toggles).toHaveLength(1);
  });

  it("renders git diff style comparison for Edit tool calls", async () => {
    const editItem: ProcessItem = {
      type: "tool",
      text: "Edit",
      path: "src/utils.ts",
      args: {
        file_path: "src/utils.ts",
        old_string: "const a = 1;",
        new_string: "const a = 2;\nconst b = 3;",
      },
    };
    await render([editItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("src/utils.ts");
    expect(container.textContent).toContain("-");
    expect(container.textContent).toContain("const a = 1;");
    expect(container.textContent).toContain("+");
    expect(container.textContent).toContain("const a = 2;");
    expect(container.textContent).toContain("const b = 3;");
  });

  it("renders bash command, tool name and execution result", async () => {
    const bashItem: ProcessItem = {
      type: "tool",
      text: "Bash",
      args: {
        command: "git status",
        description: "Check working tree",
      },
      result: {
        stdout: "On branch main\nnothing to commit",
        stderr: "",
      },
    };
    await render([bashItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("Bash");
    expect(container.textContent).toContain("Check working tree");
    expect(container.textContent).toContain("git status");
    expect(container.textContent).toContain("执行结果");

    expect(container.textContent).toContain("On branch main");
  });

  it("caps oversized bash output on expand and reveals full text on demand", async () => {
    const bigOutput = "A".repeat(40_000) + "__TAIL_MARKER__";
    const bashItem: ProcessItem = {
      type: "tool",
      text: "Bash",
      args: { command: "cat huge.log" },
      result: { stdout: bigOutput, stderr: "" },
    };
    await render([bashItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).not.toContain("__TAIL_MARKER__");
    expect(container.textContent).toContain("已截断显示前");

    const showAll = [...container.querySelectorAll("button")].find((el) =>
      el.textContent?.includes("显示全部"),
    );
    expect(showAll).toBeTruthy();
    await act(async () => {
      showAll!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.textContent).toContain("__TAIL_MARKER__");
  });

  it("reuses edit rows without caching another tool's fallback path", async () => {
    const args = { old_string: "before", new_string: "after" };
    await render([
      { type: "tool", text: "Edit", path: "src/first.ts", args },
      { type: "tool", text: "Edit", path: "src/second.ts", args },
    ]);
    await clickButton("展开工具参数");
    await clickButton("展开工具参数");
    const headers = container.querySelectorAll("span.truncate[title]");
    expect(Array.from(headers, el => el.textContent)).toEqual(["src/first.ts", "src/second.ts"]);
  });

  it("copies the full edit and retains leading empty context when expanding", async () => {
    const old_string = "\n" + "行\r\n".repeat(400) + "最后一行";
    const new_string = "🙂\n" + old_string;
    await render([{ type: "tool", text: "Edit", args: { old_string, new_string } }]);
    await clickButton("展开工具参数");
    expect(container.textContent).toContain("+1");
    expect(container.textContent).not.toContain("-1");
    expect(container.textContent).not.toContain("最后一行");
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    try {
      await clickButton(i18n.t("chat.copy"));
      expect(copy).toHaveBeenCalledExactlyOnceWith(new_string);
    } finally {
      copy.mockRestore();
    }
    await clickButton(i18n.t("chat.toolPayloadShowAll"));
    expect(container.textContent).toContain("最后一行");
    expect(container.textContent).not.toContain("-1");
  });

  it("caps oversized diff previews and expands all lines on click", async () => {
    const content = Array.from({ length: 450 }, (_, i) => `line-${i}`).join("\n");
    const editItem: ProcessItem = {
      type: "tool",
      text: "Write",
      path: "src/big.ts",
      args: { file_path: "src/big.ts", content },
    };
    await render([editItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("line-0");
    expect(container.textContent).not.toContain("line-449");
    expect(container.textContent).toContain("已显示前 400 行差异");

    const showAll = [...container.querySelectorAll("button")].find((el) =>
      el.textContent?.includes("显示全部"),
    );
    await act(async () => {
      showAll!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.textContent).toContain("line-449");
  });
});

describe("ProcessDisclosure file chips", () => {
  const IMAGE: ProcessItem = {
    type: "tool",
    text: "Read",
    path: "/ws/.tmp-parent-review-snapshot-2024.png",
  };

  it("renders the tool call's file name", async () => {
    await render([IMAGE]);
    expect(container.textContent).toContain(".tmp-parent-review-snapshot-2024.png");
  });

  it("keeps the chip inert without a workspace root", async () => {
    await render([IMAGE]);
    const chips = [...container.querySelectorAll("button")].filter((el) =>
      el.textContent?.includes(".tmp-parent-review-snapshot-2024.png"),
    );
    expect(chips).toHaveLength(0);
  });

  it("opens the target file when the chip is clicked", async () => {
    const openFile = vi.fn(async (_path: string) => {});
    const original = useFilesStore.getState().openFile;
    useFilesStore.setState({ openFile });
    resolveMock.mockClear();
    try {
      await render([IMAGE], { workspacePath: "/ws" });
      const chip = [...container.querySelectorAll<HTMLButtonElement>("button")].find((el) =>
        el.textContent?.includes(".tmp-parent-review-snapshot-2024.png"),
      );
      expect(chip, "file chip as a button").toBeTruthy();
      expect(chip!.getAttribute("title")).toBe("/ws/.tmp-parent-review-snapshot-2024.png");
      await act(async () => chip!.click());
      await vi.waitFor(() => expect(openFile).toHaveBeenCalled());
      // Relative tool paths anchor at the session workspace, and the chip
      // hands the resolver the full path (not the truncated label).
      expect(resolveMock).toHaveBeenCalledWith(
        "/ws/.tmp-parent-review-snapshot-2024.png",
        "/ws",
      );
      expect(openFile.mock.calls[0][0]).toBe("/ws/.tmp-parent-review-snapshot-2024.png");
    } finally {
      useFilesStore.setState({ openFile: original });
    }
  });

  it("resolves a relative tool path against the workspace", async () => {
    const openFile = vi.fn(async (_path: string) => {});
    const original = useFilesStore.getState().openFile;
    useFilesStore.setState({ openFile });
    resolveMock.mockClear();
    resolveMock.mockImplementation(async () => "/ws/shots/a.png");
    try {
      await render([{ type: "tool", text: "Read", path: "shots/a.png" }], {
        workspacePath: "/ws",
      });
      const chip = [...container.querySelectorAll<HTMLButtonElement>("button")].find((el) =>
        el.textContent?.includes("a.png"),
      );
      await act(async () => chip!.click());
      await vi.waitFor(() => expect(openFile).toHaveBeenCalled());
      expect(resolveMock).toHaveBeenCalledWith("shots/a.png", "/ws");
      expect(openFile.mock.calls[0][0]).toBe("/ws/shots/a.png");
    } finally {
      resolveMock.mockReset();
      resolveMock.mockImplementation(async (path: string) => path);
      useFilesStore.setState({ openFile: original });
    }
  });

  it("does not offer a chip for a folder target", async () => {
    await render(
      [{ type: "tool", text: "Grep", path: "/ws/drafts" }],
      { workspacePath: "/ws" },
    );
    expect(container.textContent).toContain("drafts");
    const chips = [...container.querySelectorAll("button")].filter(
      (el) => el.getAttribute("title") === "/ws/drafts",
    );
    expect(chips).toHaveLength(0);
  });

  function chipButton(title: string) {
    return [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (el) => el.getAttribute("title") === title,
    );
  }

  it("names the chip button as an open action", async () => {
    await render([IMAGE], { workspacePath: "/ws" });
    expect(chipButton(IMAGE.path!)?.getAttribute("aria-label")).toBe(
      "打开 .tmp-parent-review-snapshot-2024.png",
    );
  });

  it.each(["~/notes/todo.md", "../other/a.png"])(
    "offers no button for %s, which the resolver rejects",
    async (path) => {
      await render([{ type: "tool", text: "Read", path }], { workspacePath: "/ws" });
      expect(container.textContent).toContain(path.split("/").pop());
      expect(chipButton(path)).toBeUndefined();
    },
  );

  it("treats a read/edit target as a file even without an extension", async () => {
    await render(
      [
        { type: "tool", text: "Read", path: "/ws/Makefile" },
        { type: "tool", text: "Edit", path: "/ws/Dockerfile" },
      ],
      { workspacePath: "/ws" },
    );
    expect(chipButton("/ws/Makefile")).toBeTruthy();
    expect(chipButton("/ws/Dockerfile")).toBeTruthy();
  });

  it("treats a listing target as a folder even with a dot in its name", async () => {
    await render(
      [
        { type: "tool", text: "LS", path: "/ws/release/v1.2" },
        { type: "tool", text: "Glob", path: "/ws/pkg.old" },
      ],
      { workspacePath: "/ws" },
    );
    expect(container.textContent).toContain("v1.2");
    expect(chipButton("/ws/release/v1.2")).toBeUndefined();
    expect(chipButton("/ws/pkg.old")).toBeUndefined();
  });

  it("keeps settled tool rows memoized across a live thinking flush", async () => {
    const settled: ProcessItem[] = Array.from({ length: 8 }, (_, i) => ({
      type: "tool",
      text: "Read",
      path: `/ws/src/f${i}.ts`,
    }));
    const props = { workspacePath: "/ws", turnLive: true };
    await render([...settled, { type: "thinking", text: "思考", live: true }], props);
    const before = vi.mocked(StepRow).mock.calls.length;
    // The next stream flush: same tool item references, a new thinking item.
    await render([...settled, { type: "thinking", text: "思考中，继续", live: true }], props);
    expect(vi.mocked(StepRow).mock.calls.length - before).toBe(0);
  });
});
