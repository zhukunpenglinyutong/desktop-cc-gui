import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ipc } from "@/lib/ipc";

import { useComposerImages, type ComposerImages } from "./use-composer-images";
import { useChatStore } from "../store";
import { dropComposerState } from "../store/attachments";
import { NO_ATTACHMENT_MOVES, moveComposerState } from "../store/attachments";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    importAttachments: vi.fn(async (paths: string[]) =>
      paths.map((p) => `/sandbox/${p.split("/").pop()}`),
    ),
    readFile: vi.fn(async () => ({ kind: "other" })),
    savePastedImage: vi.fn(async () => "/sandbox/pasted.png"),
    deleteSession: vi.fn(async () => {}),
    removeWorkspace: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
  },
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const KEY = "claude/s-1";

let latest: ComposerImages;

function Harness({ sessionKey = KEY }: { sessionKey?: string }) {
  latest = useComposerImages(sessionKey);
  return null;
}

function reset() {
  useChatStore.setState({
    composerAttachments: {},
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    workspaces: [],
    openTabs: [],
    active: null,
  });
}

describe("useComposerImages.importImageFiles", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    vi.clearAllMocks();
    reset();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(<Harness />);
    });
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    reset();
  });

  it("attaches sandboxed copies of picked images, deduped", async () => {
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png", "/tmp/b.jpg"], true);
    });
    expect(vi.mocked(ipc.importAttachments)).toHaveBeenCalledWith([
      "/tmp/a.png",
      "/tmp/b.jpg",
    ]);
    expect(latest.images).toEqual(["/sandbox/a.png", "/sandbox/b.jpg"]);

    // Picking the same file again must not duplicate the chip.
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png"], true);
    });
    expect(latest.images).toEqual(["/sandbox/a.png", "/sandbox/b.jpg"]);
  });

  it("refuses images for engines without image input, without touching the backend", async () => {
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png"], false);
    });
    expect(latest.images).toEqual([]);
    expect(latest.imageError).toBeTruthy();
    expect(vi.mocked(ipc.importAttachments)).not.toHaveBeenCalled();
  });

  it("deduplicates repeated paths within one import, including thumbnail reads", async () => {
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png", "/tmp/a.png", "/tmp/b.png"], true);
    });
    // The native importer assigns a new UUID to each copy.
    expect(ipc.importAttachments).toHaveBeenCalledWith(["/tmp/a.png", "/tmp/b.png"]);
    expect(latest.images).toEqual(["/sandbox/a.png", "/sandbox/b.png"]);
    expect(vi.mocked(ipc.readFile).mock.calls.map(([path]) => path)).toEqual(latest.images);
  });

  it("surfaces an import failure instead of attaching", async () => {
    vi.mocked(ipc.importAttachments).mockRejectedValueOnce(new Error("boom"));
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png"], true);
    });
    expect(latest.images).toEqual([]);
    expect(latest.imageError).toContain("boom");
  });

  it("keeps attachments under the session key they were added for", async () => {
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png"], true);
    });
    // The state lives in the store, not in the hook's instance: another
    // session reads its own (empty) slice, and this one keeps its chip.
    expect(useChatStore.getState().composerAttachments[KEY]?.images).toEqual([
      "/sandbox/a.png",
    ]);
    await act(async () => {
      root.render(<Harness sessionKey="claude/s-2" />);
    });
    expect(latest.images).toEqual([]);
    await act(async () => {
      root.render(<Harness />);
    });
    expect(latest.images).toEqual(["/sandbox/a.png"]);
  });

  it("does not resurrect a removed attachment when its preview resolves late", async () => {
    let release: (() => void) | null = null;
    vi.mocked(ipc.readFile).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = () =>
            resolve({ kind: "image", dataUrl: "data:image/png;base64,AA==" } as never);
        }),
    );
    await act(async () => {
      latest.importImageFiles(["/tmp/a.png"], true);
    });
    const path = "/sandbox/a.png";
    await act(async () => {
      latest.removeImage(path);
    });
    expect(latest.images).toEqual([]);
    await act(async () => {
      release?.();
      await Promise.resolve();
    });
    // An empty slice is stored as absent, so nothing (least of all a preview
    // for the removed path) survives the late resolve.
    expect(useChatStore.getState().composerAttachments[KEY]).toBeUndefined();
  });
});

describe("useComposerImages.pasteImages", () => {
  const PENDING = "new:claude:/tmp/ws";
  const NATIVE = "claude/s-1";
  let container: HTMLDivElement;
  let root: Root;

  async function show(sessionKey: string) {
    await act(async () => {
      root.render(<Harness sessionKey={sessionKey} />);
    });
  }

  /** Paste one PNG and wait until FileReader has handed it to the backend. */
  async function startPaste() {
    const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "shot.png", {
      type: "image/png",
    });
    await act(async () => {
      latest.pasteImages([file]);
      for (
        let i = 0;
        i < 50 && vi.mocked(ipc.savePastedImage).mock.calls.length === 0;
        i++
      ) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
    });
    expect(vi.mocked(ipc.savePastedImage)).toHaveBeenCalledTimes(1);
  }

  async function settle() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  beforeEach(() => {
    vi.clearAllMocks();
    reset();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    reset();
  });

  it("lands a paste still being saved on the key its tab moved to", async () => {
    let finish: (path: string) => void = () => {};
    vi.mocked(ipc.savePastedImage).mockImplementationOnce(
      () =>
        new Promise<string>((resolve) => {
          finish = resolve;
        }),
    );
    await show(PENDING);
    await startPaste();

    // The CLI reports the native id while the file is still being written.
    await act(async () => {
      useChatStore.setState((s) => moveComposerState(s, PENDING, NATIVE));
    });
    await show(NATIVE);
    await act(async () => {
      finish("/sandbox/late.png");
    });
    await settle();

    expect(latest.images).toEqual(["/sandbox/late.png"]);
    // Nothing is left under the pending key for the next new chat to inherit.
    expect(useChatStore.getState().composerAttachments[PENDING]).toBeUndefined();
  });

  it("follows the move with a callback captured before it (file picker)", async () => {
    // "Add → Files" awaits the native dialog with the click-time callbacks;
    // the tab may adopt its native id while the dialog is open.
    await show(PENDING);
    const importFromPicker = latest.importImageFiles;
    await act(async () => {
      useChatStore.setState((s) => moveComposerState(s, PENDING, NATIVE));
    });
    await show(NATIVE);

    await act(async () => {
      importFromPicker(["/tmp/pic.png"], true);
    });
    await settle();

    expect(latest.images).toEqual(["/sandbox/pic.png"]);
    expect(useChatStore.getState().composerAttachments[PENDING]).toBeUndefined();
  });

  it("keeps a paste made after the move in the chat that reuses the key", async () => {
    useChatStore.setState((s) => moveComposerState(s, PENDING, NATIVE));
    await show(PENDING);
    await startPaste();
    await settle();

    expect(latest.images).toEqual(["/sandbox/pasted.png"]);
    expect(useChatStore.getState().composerAttachments[NATIVE]).toBeUndefined();
  });

  it.each(["success", "failure"])("ignores a late paste %s after adoption and deletion", async (outcome) => {
    const upload = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedImage).mockReturnValueOnce(upload.promise);
    await show(PENDING);
    await startPaste();
    await act(async () => {
      useChatStore.setState((s) => moveComposerState(s, PENDING, NATIVE));
      await useChatStore.getState().deleteSession("claude", "s-1");
    });
    await show(PENDING);
    await act(async () => {
      if (outcome === "success") upload.resolve("/sandbox/late.png");
      else upload.reject(new Error("late"));
    });
    expect(useChatStore.getState().composerAttachments).toEqual({});
    expect(ipc.readFile).not.toHaveBeenCalled();
  });

  it("does not attach a late paste to a new chat reusing a closed draft key", async () => {
    const upload = Promise.withResolvers<string>();
    vi.mocked(ipc.savePastedImage).mockReturnValueOnce(upload.promise);
    await show(PENDING);
    await startPaste();

    await act(async () => {
      useChatStore.setState((s) => dropComposerState(s, [PENDING]));
      // The next new chat uses the same workspace/engine key.
      useChatStore.setState({
        openTabs: [{ engine: "claude", sessionId: null, workspacePath: "/tmp/ws" }],
      });
    });
    await show(PENDING);
    await act(async () => {
      upload.resolve("/sandbox/old-draft.png");
      await upload.promise;
    });

    expect(latest.images).toEqual([]);
    expect(useChatStore.getState().composerAttachments[PENDING]).toBeUndefined();
    expect(ipc.readFile).not.toHaveBeenCalled();
  });

  it("invalidates an open picker when its empty workspace is removed, even after key reuse", async () => {
    const ws = { id: "w", name: "ws", path: "/tmp/ws", lastOpenedAt: null, sortOrder: null, groupId: null };
    const tab = { engine: "claude", sessionId: null, workspacePath: ws.path };
    useChatStore.setState({ workspaces: [ws], openTabs: [tab], active: tab });
    await show(PENDING);
    const picker = latest.importImageFiles;
    await act(async () => {
      await useChatStore.getState().removeWorkspace(ws.id);
      useChatStore.setState({ workspaces: [ws], openTabs: [tab], active: tab });
    });
    await act(async () => {
      latest.importImageFiles(["/tmp/current.png"], true);
      picker(["/tmp/old.png"], true);
      picker(["/tmp/old.png"], false);
    });
    expect(ipc.importAttachments).toHaveBeenCalledTimes(1);
    expect(latest.images).toEqual(["/sandbox/current.png"]);
    expect(latest.imageError).toBeNull();
  });

  it("keeps a paste made with no tab open under the unbound key", async () => {
    await show("");
    await startPaste();
    await settle();

    expect(latest.images).toEqual(["/sandbox/pasted.png"]);
    expect(useChatStore.getState().composerAttachments[""]?.images).toEqual([
      "/sandbox/pasted.png",
    ]);
  });

  it("keeps a late file reader failure on the tab that initiated the paste", async () => {
    let fail!: () => void;
    const reader = vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementationOnce(function (
      this: FileReader,
    ) {
      fail = () => {
        Object.defineProperty(this, "error", { value: new DOMException("read failed", "NotReadableError") });
        this.dispatchEvent(new ProgressEvent("error"));
      };
    });
    try {
      await show(NATIVE);
      act(() => latest.pasteImages([new File(["a"], "img.png", { type: "image/png" })]));
      await show("claude/another");
      act(() => fail());
      expect(latest.imageError).toBeNull();
      expect(useChatStore.getState().composerAttachments[NATIVE]?.error).toContain("read failed");
      expect(ipc.savePastedImage).not.toHaveBeenCalled();
    } finally {
      reader.mockRestore();
    }
  });

  it("keeps late import errors on the original tab", async () => {
    const pending = Promise.withResolvers<string[]>();
    vi.mocked(ipc.importAttachments).mockReturnValueOnce(pending.promise);
    await show(NATIVE);
    act(() => latest.importImageFiles(["/tmp/img.png"], true));
    await show("claude/another");
    await act(async () => { pending.reject(new Error("image missing")); });
    expect(latest.imageError).toBeNull();
    expect(useChatStore.getState().composerAttachments[NATIVE]?.error).toContain("image missing");
  });
});
