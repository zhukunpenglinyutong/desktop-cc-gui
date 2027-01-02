import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GitStatus } from "@/lib/ipc";
import { useGitStore } from "./store";

const ipcMock = vi.hoisted(() => ({
  gitDiff: vi.fn(),
  gitDiffImages: vi.fn(),
  gitStatus: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({ ipc: ipcMock }));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));
// The lightbox pulls in the native browser/webview bridges; not part of this
// view's rendering contract.
vi.mock("@/components/base/image-lightbox", () => ({ ImageLightbox: () => null }));

import { DiffView } from "./DiffView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const status: GitStatus = { branch: "main", staged: [], unstaged: [], untracked: [] };
const file = "src/version/changelog.ts";
const entry = { path: file, status: "modified", additions: 38, deletions: 0 };

function CurrentDiff() {
  const view = useGitStore((s) => s.diffView);
  const current = useGitStore((s) => s.statusByWorkspace["/ws"]);
  return view && <DiffView {...view} status={current} onBack={() => {}} />;
}

describe("DiffView", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    useGitStore.setState({
      diffView: null,
      statusByWorkspace: { "/ws": status },
      fetchedAtByWorkspace: { "/ws": Date.now() },
      errorByWorkspace: {},
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    container.remove();
    vi.resetAllMocks();
  });

  async function render(target: { file: string; staged: boolean }, initial = status) {
    await act(async () => {
      useGitStore.setState({ statusByWorkspace: { "/ws": initial } });
      useGitStore.getState().openDiff("/ws", target);
      root.render(<CurrentDiff />);
    });
  }

  it("follows an externally staged change when the cached unstaged row returns an empty patch", async () => {
    ipcMock.gitDiff.mockResolvedValueOnce("").mockResolvedValueOnce("@@ -28,0 +29 @@\n+1.3.0");
    ipcMock.gitStatus.mockResolvedValue({ ...status, staged: [entry] });
    await render({ file, staged: false }, { ...status, unstaged: [entry] });
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(1);
    expect(ipcMock.gitDiff.mock.calls).toEqual([["/ws", file, false], ["/ws", file, true]]);
    expect(container.textContent).toContain("git.staged");
    expect(container.textContent).toContain("+1.3.0");
  });

  it("shows an empty state after the file was committed and removes the stale row", async () => {
    ipcMock.gitDiff.mockResolvedValue("");
    ipcMock.gitStatus.mockResolvedValue(status);
    await render({ file, staged: true }, { ...status, staged: [entry] });
    expect(container.textContent).toContain("git.noChanges");
    expect(container.querySelector(".code-typography")).toBeNull();
    expect(useGitStore.getState().statusByWorkspace["/ws"]?.staged).toEqual([]);
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(1);
    expect(ipcMock.gitDiff).toHaveBeenCalledTimes(1);
  });

  it("does not keep refreshing when the file moves again or still has no patch", async () => {
    ipcMock.gitDiff.mockResolvedValue("");
    ipcMock.gitStatus.mockResolvedValue({ ...status, untracked: [{ ...entry, status: "added" }] });
    await render({ file, staged: true }, { ...status, staged: [entry] });
    expect(ipcMock.gitDiff.mock.calls).toEqual([["/ws", file, true], ["/ws", file, false]]);
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain("git.unstaged");
    expect(container.textContent).toContain("git.diffUnavailable");
  });

  it("surfaces a failed status check instead of claiming the file is clean", async () => {
    ipcMock.gitDiff.mockResolvedValue("");
    ipcMock.gitStatus.mockRejectedValue(new Error("index unavailable"));
    await render({ file, staged: false }, { ...status, unstaged: [entry] });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("index unavailable");
    expect(container.textContent).not.toContain("git.noChanges");
    expect(ipcMock.gitDiff).toHaveBeenCalledTimes(1);
  });

  it("keeps the requested side for partial staging and rereads on another click with the same counts", async () => {
    const partial = { ...status, staged: [entry], unstaged: [entry] };
    ipcMock.gitDiff.mockResolvedValueOnce("+first").mockResolvedValueOnce("+second");
    await render({ file, staged: false }, partial);
    expect(container.textContent).toContain("+first");
    await act(async () => useGitStore.setState({ statusByWorkspace: { "/ws": { ...partial } } }));
    expect(ipcMock.gitDiff).toHaveBeenCalledTimes(1);
    await render({ file, staged: false }, partial);
    expect(ipcMock.gitDiff.mock.calls).toEqual([["/ws", file, false], ["/ws", file, false]]);
    expect(container.textContent).toContain("+second");
    expect(ipcMock.gitStatus).not.toHaveBeenCalled();
  });

  it("does not replace a newer file or refresh for a late empty response", async () => {
    let finish!: (patch: string) => void;
    ipcMock.gitDiff.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce("+current");
    await render({ file, staged: false }, { ...status, unstaged: [entry] });
    await render({ file: "other.ts", staged: false });
    await act(async () => finish(""));
    expect(container.textContent).toContain("+current");
    expect(ipcMock.gitStatus).not.toHaveBeenCalled();
  });

  it("renders both revisions for a changed image instead of patch text", async () => {
    ipcMock.gitDiffImages.mockResolvedValue({
      old: "data:image/png;base64,b2xk",
      new: "data:image/png;base64,bmV3",
    });
    await render({ file: "brand/logo.png", staged: false });
    expect(ipcMock.gitDiffImages).toHaveBeenCalledWith("/ws", "brand/logo.png", false);
    expect(ipcMock.gitDiff).not.toHaveBeenCalled();
    const sources = [...container.querySelectorAll("img")].map((img) => img.getAttribute("src"));
    expect(sources).toEqual(["data:image/png;base64,b2xk", "data:image/png;base64,bmV3"]);
    expect(container.textContent).toContain("git.imageBefore");
    expect(container.textContent).toContain("git.imageAfter");
  });

  it("shows one pane for an added image", async () => {
    ipcMock.gitDiffImages.mockResolvedValue({
      old: null,
      new: "data:image/webp;base64,bmV3",
    });
    await render({ file: "brand/hero.webp", staged: true });
    expect(container.querySelectorAll("img")).toHaveLength(1);
    expect(container.textContent).toContain("git.newFile");
    expect(container.textContent).not.toContain("git.imageBefore");
    expect(ipcMock.gitDiff).not.toHaveBeenCalled();
  });

  it("keeps rendering patch text for non-image files", async () => {
    ipcMock.gitDiff.mockResolvedValue("@@ -1 +1 @@\n-old\n+new");
    await render({ file: "src/app.ts", staged: false });
    expect(ipcMock.gitDiffImages).not.toHaveBeenCalled();
    expect(container.textContent).toContain("+new");
  });

  it("does not number the missing-newline marker as a source line", async () => {
    ipcMock.gitDiff.mockResolvedValue(
      "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n",
    );
    await render({ file: "src/app.ts", staged: false });
    const rows = [...container.querySelectorAll("div.font-mono")].map((row) =>
      [...row.children].map((cell) => cell.textContent?.trim()).join("|"),
    );
    expect(rows.slice(1, 6)).toEqual([
      "1|1|a",
      "2||-b",
      "||\\ No newline at end of file",
      "|2|+c",
      "||\\ No newline at end of file",
    ]);
  });
});
