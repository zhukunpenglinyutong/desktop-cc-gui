import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ToolPayloadViewer } from "./ToolPayloadViewer";

const IMAGE = "data:image/png;base64,aGk=";
const THUMB = "data:image/png;base64,VElOVw==";
const FULL = "data:image/png;base64,RlVMTA==";
const IMAGE_REF = `ccgui-image:${"c".repeat(64)}.png`;
const SVG = "data:image/svg+xml;base64,PHN2Zy8+";

const clipboard = vi.hoisted(() => vi.fn(async (_text: string) => true));
vi.mock("@/lib/clipboard", () => ({ copyText: clipboard }));

const imageHarness = vi.hoisted(() => ({
  loadSessionImage: vi.fn(async (_reference: string, full?: boolean): Promise<string> =>
    full ? "data:image/png;base64,RlVMTA==" : "data:image/png;base64,VElOVw==",
  ),
  readFile: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    loadSessionImage: imageHarness.loadSessionImage,
    readFile: imageHarness.readFile,
  },
}));

vi.mock("@/components/base/image-lightbox", () => ({
  ImageLightbox: ({ src }: { src: string }) => (
    <div data-testid="lightbox">{src}</div>
  ),
}));

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

describe("ToolPayloadViewer", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    imageHarness.loadSessionImage.mockClear();
    imageHarness.readFile.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  const render = async (element: ReactNode) => {
    await act(async () => {
      root.render(element);
    });
  };

  it("copies the entire edit even before expanding a truncated diff, then copies only the command", async () => {
    const replacement = "测试行\n".repeat(440) + "最后一行🌍";
    await render(<ToolPayloadViewer toolName="Edit" args={{ old_string: "before", new_string: replacement }} />);
    expect(container.textContent).not.toContain("最后一行");
    const copy = () => container.querySelector<HTMLButtonElement>("button[aria-label]")!.click();
    await act(async () => copy());
    expect(clipboard).toHaveBeenLastCalledWith(replacement);
    await render(<ToolPayloadViewer toolName="bash" args={{ command: "echo 你好" }} result="receipt" />);
    await act(async () => copy());
    expect(clipboard).toHaveBeenLastCalledWith("echo 你好");
  });

  it("renders an inline image from a terminal tool result", async () => {
    await render(
      <ToolPayloadViewer
        toolName="bash"
        args={{ command: "capture-screen" }}
        result={[
          { type: "input_text", text: "截图如下" },
          { type: "input_image", image_url: IMAGE },
        ]}
      />,
    );

    const image = container.querySelector<HTMLImageElement>("img");
    expect(image?.getAttribute("src")).toBe(IMAGE);
    expect(container.textContent).toContain("截图如下");
    expect(container.textContent).not.toContain("input_image");
  });

  it("loads a stored image reference as a thumbnail and opens its original", async () => {
    await render(
      <ToolPayloadViewer
        toolName="bash"
        args={{ command: "capture-screen" }}
        result={[{ type: "input_image", image_url: IMAGE_REF }]}
      />,
    );

    expect(imageHarness.loadSessionImage).toHaveBeenCalledWith(IMAGE_REF, false);
    expect(container.querySelector<HTMLImageElement>("img")?.getAttribute("src")).toBe(THUMB);

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="image"]')?.click();
    });
    await act(async () => {});

    expect(imageHarness.loadSessionImage).toHaveBeenLastCalledWith(IMAGE_REF, true);
    expect(container.querySelector('[data-testid="lightbox"]')?.textContent).toBe(FULL);
  });

  it("does not render SVG data as an image", async () => {
    await render(
      <ToolPayloadViewer
        toolName="bash"
        args={{ command: "capture-screen" }}
        result={[{ type: "input_image", image_url: SVG }]}
      />,
    );

    expect(container.querySelector("img")).toBeNull();
    expect(imageHarness.loadSessionImage).not.toHaveBeenCalled();
    expect(container.textContent).toContain("image/svg+xml");
  });

  it("preserves the order of mixed text and image result parts", async () => {
    await render(
      <ToolPayloadViewer
        toolName="bash"
        args={{ command: "capture-screen" }}
        result={[
          { type: "input_text", text: "before" },
          { type: "input_image", image_url: IMAGE },
          { type: "input_text", text: "after" },
        ]}
      />,
    );

    const resultNodes = Array.from(container.querySelectorAll("pre, img"));
    expect(resultNodes.map((node) => node.tagName === "IMG" ? node.getAttribute("src") : node.textContent)).toEqual([
      "capture-screen",
      "before",
      IMAGE,
      "after",
    ]);
  });

  it("keeps ordinary terminal output in the result panel", async () => {
    await render(
      <ToolPayloadViewer
        toolName="terminal"
        args={{ command: "pwd" }}
        result={{ stdout: "D:/workspace\n", stderr: "" }}
      />,
    );

    expect(container.textContent).toContain("$pwd");
    expect(container.textContent).toContain("D:/workspace");
    expect(container.querySelectorAll("pre")).toHaveLength(2);
  });

  it("displays the complete exec_command, working directory and options", async () => {
    const command = '  Get-Content "two words.txt"\n  ';
    const options = { workdir: "D:/工作目录/with space", yield_time_ms: 250, tty: false };
    await render(
      <ToolPayloadViewer
        toolName="exec_command"
        args={{ cmd: command, description: "Read a file", ...options }}
        result="output"
      />,
    );

    const blocks = [...container.querySelectorAll("pre")].map((block) => block.textContent);
    expect(blocks).toHaveLength(3);
    expect(blocks[0]).toBe(command);
    expect(JSON.parse(blocks[1]!)).toEqual(options);
    expect(blocks[2]).toBe("output");
    expect(container.textContent).toContain("Read a file");
  });

  it.each(['"example"', "  first line\n  中文🚀\n", "  "])(
    "shows literal custom input %j without changing it",
    async (input) => {
      await render(<ToolPayloadViewer toolName="custom_editor" args={input} result="done" />);
      expect([...container.querySelectorAll("pre")].map((block) => block.textContent)).toEqual([input, "done"]);
    },
  );

  it("shows an explicitly empty custom input when its details are expanded", async () => {
    await render(<ToolPayloadViewer toolName="custom_editor" args="" />);
    expect(container.querySelector("pre")?.textContent).toBe("");
    await render(<ToolPayloadViewer toolName="custom_editor" />);
    expect(container.querySelector("pre")).toBeNull();
  });

  it.each([`ccgui-image:${"a".repeat(64)}.svg`, "ccgui-image:../file.png", "/tmp/img.png"])(
    "keeps unsupported references as text without reading them: %s", async (image_url) => {
      await render(<ToolPayloadViewer toolName="view_image" result={[{ type: "input_image", image_url }]} />);
      expect(container.textContent).toContain(image_url);
      expect(container.querySelector("img")).toBeNull();
      expect(imageHarness.loadSessionImage).not.toHaveBeenCalled();
      expect(imageHarness.readFile).not.toHaveBeenCalled();
    },
  );

  it("checks the actual thumbnail and original before displaying them", async () => {
    const stored = (key: string) => <ToolPayloadViewer toolName="capture"
      result={[{ type: "image", ccguiImage: `ccgui-image:${key.repeat(64)}.png` }]} />;
    imageHarness.loadSessionImage.mockResolvedValueOnce(SVG);
    await render(stored("1"));
    expect(container.querySelector("img")).toBeNull();
    imageHarness.loadSessionImage.mockResolvedValueOnce(THUMB).mockResolvedValueOnce(SVG);
    await render(stored("2"));
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="image"]')!.click());
    expect(container.querySelector('[data-testid="lightbox"]')?.textContent).not.toBe(SVG);
    expect(imageHarness.loadSessionImage).toHaveBeenCalledTimes(3);
  });

  it("does not send a mixed-case data URL to file IPC", async () => {
    imageHarness.readFile.mockRejectedValueOnce(new Error("unexpected read"));
    const image_url = IMAGE.replace("data:", "DATA:");
    await render(<ToolPayloadViewer toolName="view_image" result={[{ type: "input_image", image_url }]} />);
    expect(imageHarness.readFile).not.toHaveBeenCalled();
    expect(container.querySelector("img")?.getAttribute("src")).toBe(IMAGE);
  });

  it("shares the preview limit across parts and restores the full result without splitting an emoji", async () => {
    const before = "文".repeat(20000);
    const after = "a".repeat(11999) + "🚀" + "b".repeat(20000);
    const result = [{ type: "text", text: before }, { type: "input_image", image_url: IMAGE },
      { type: "text", text: after }, { type: "text", text: "tail" }];
    await render(<ToolPayloadViewer toolName="capture" result={result} />);
    const text = () => [...container.querySelectorAll("pre")].map(el => el.textContent).join("");
    expect(text()).toBe(before + "a".repeat(11999));
    await act(async () => [...container.querySelectorAll("button")].at(-1)!.click());
    expect(text()).toBe(before + after + "tail");
  });

  it("renders MCP images alongside nested diagnostics and edit diffs", async () => {
    const result = { status: "failed", error: "disk full", result: { content: [
      { type: "text", text: "before" }, { type: "image", ccguiImage: IMAGE_REF },
    ] } };
    await render(<ToolPayloadViewer toolName="capture" result={result} />);
    expect(container.textContent).toContain("disk full");
    expect(container.textContent).toContain("before");
    expect(container.querySelector("img")?.getAttribute("src")).toBe(THUMB);
    await render(<ToolPayloadViewer toolName="Edit" args={{ old_string: "old", new_string: "new" }}
      result={[{ type: "input_image", image_url: IMAGE }]} />);
    expect(container.textContent).toContain("old");
    expect(container.querySelector("img")?.getAttribute("src")).toBe(IMAGE);
  });

  it("loads only the first twelve stored images until expanded", async () => {
    const contentItems = Array.from({ length: 15 }, (_, n) => ({
      type: "inputImage", imageUrl: `ccgui-image:${(n + 1).toString(16).padStart(64, "0")}.png`,
    }));
    await render(<ToolPayloadViewer toolName="capture" result={{ contentItems }} />);
    expect(imageHarness.loadSessionImage).toHaveBeenCalledTimes(12);
    expect(container.querySelectorAll("img")).toHaveLength(12);
    await act(async () => [...container.querySelectorAll("button")].at(-1)!.click());
    expect(imageHarness.loadSessionImage).toHaveBeenCalledTimes(15);
    expect(container.querySelectorAll("img")).toHaveLength(15);
  });

  it("bounds the number of tiny mixed parts even below the character limit", async () => {
    const result = [{ type: "input_image", image_url: IMAGE },
      ...Array.from({ length: 250 }, () => ({ type: "input_text", text: "字" }))];
    await render(<ToolPayloadViewer toolName="capture" result={result} />);
    expect(container.querySelectorAll("pre, img")).toHaveLength(128);
    await act(async () => [...container.querySelectorAll("button")].at(-1)!.click());
    expect(container.querySelectorAll("pre, img")).toHaveLength(251);
  });

  it.each(["  one\n  two\n", "   ", ""])("preserves literal output %j", async (output) => {
    await render(<ToolPayloadViewer toolName="exec_command" args={{ cmd: "pwd" }} result={output} />);
    expect([...container.querySelectorAll("pre")].at(-1)?.textContent).toBe(output);
  });
});
