// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import Markdown from "./Markdown";
import { openChatLocalFile } from "../open-chat-file";

vi.mock("../open-chat-file", () => ({
  openChatFilePath: vi.fn(),
  openChatLocalFile: vi.fn(),
}));

const session = { engine: "codex", sessionId: "demo", workspacePath: "D:/demo" };

describe("scoped desktop message file links", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeAll(() => vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true));
  afterAll(() => vi.unstubAllGlobals());

  beforeEach(() => {
    vi.resetAllMocks();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it.each([
    ["file:///D:/demo/报告.md", false],
    ["file:///D:/demo/%E6%8A%A5%E5%91%8A.md", true],
  ])("keeps %s out of the DOM and only invokes the scoped opener on click", async (uri, streaming) => {
    await act(async () => root.render(<Markdown
      text={"[Report](" + uri + ")"}
      workspacePath={session.workspacePath}
      localFileSession={session}
      streaming={streaming}
    />));
    expect(container.querySelector("[href],[src]")).toBeNull();
    expect(openChatLocalFile).not.toHaveBeenCalled();
    const button = container.querySelector("button");
    expect(button?.textContent).toBe("Report");
    await act(async () => button?.click());
    expect(openChatLocalFile).toHaveBeenCalledOnce();
    expect(openChatLocalFile).toHaveBeenCalledWith({
      ...session, uri: "file:///D:/demo/%E6%8A%A5%E5%91%8A.md",
    });
  });

  it("leaves host URLs, image URLs, and out-of-context file URLs inert", async () => {
    await act(async () => root.render(<Markdown
      text={"[Local](file:///D:/demo/report.md)"}
      workspacePath={session.workspacePath}
    />));
    expect(container.querySelector("a, button")).toBeNull();
    await act(async () => root.render(<Markdown
      text={"[Host](file://example.invalid/demo.md) ![Image](file:///D:/demo/report.png)"}
      workspacePath={session.workspacePath}
      localFileSession={session}
    />));
    expect(container.querySelector("[href],[src],button")).toBeNull();
    expect(openChatLocalFile).not.toHaveBeenCalled();
  });
});
