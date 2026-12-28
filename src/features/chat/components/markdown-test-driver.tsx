import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, vi } from "vitest";
import Markdown from "./Markdown";

const imageIpc = vi.hoisted(() => ({
  listDir: vi.fn(),
  listFileIndex: vi.fn(),
  readFile: vi.fn(),
}));

export { imageIpc };

vi.mock("@/lib/ipc", () => ({ ipc: imageIpc }));
vi.mock("react-markdown", { spy: true });
vi.mock("@/lib/clipboard", () => ({ copyText: vi.fn(async () => true) }));

// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

/** Two-line fence so the host `pre` override renders the full CodeBlock card
 *  (single-line fences take the compact path). */
export const FENCE = "```ts\nconst a = 1;\nconst b = 2;\n```";

export let container: HTMLDivElement;
export let root: Root;

export function recreateRoot() {
  root = createRoot(container);
}

beforeEach(() => {
  imageIpc.listDir.mockReset();
  imageIpc.listFileIndex.mockReset();
  imageIpc.readFile.mockReset();
  container = document.createElement("div");
  document.body.appendChild(container);
  recreateRoot();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

export async function renderMarkdown(text: string) {
  await act(async () => {
    root.render(<Markdown text={text} workspacePath="/ws" />);
  });
}

export async function renderStream(text: string, streaming = true) {
  await act(async () => root.render(<Markdown text={text} workspacePath="/ws" streaming={streaming} />));
  await act(async () => vi.advanceTimersByTime(350));
}
