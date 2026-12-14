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

const imageHarness = vi.hoisted(() => ({
  loadSessionImage: vi.fn(async (_reference: string, full?: boolean) =>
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
});
