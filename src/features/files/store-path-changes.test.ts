import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DirEntry, FileContent } from "@/lib/ipc";
import { useFilesStore } from "./store";

const mocks = vi.hoisted(() => ({
  listDir: vi.fn(),
  readFile: vi.fn(),
  gitTreeStatus: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc: mocks }));

const entry = (name: string): DirEntry => ({ name, isDir: false, size: 0, mtimeMs: 0 });

describe("file and directory reads across path changes", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    mocks.gitTreeStatus.mockResolvedValue({ repositories: [], fileColors: {} });
    useFilesStore.setState({
      root: "/repo", children: {}, expanded: {}, loadingDirs: {}, dirErrors: {},
      repositories: {}, fileColors: {}, dirtyPaths: {}, openFiles: [], activeFilePath: null, fileStates: {},
    });
  });

  it.each([false, true])("keeps both original drafts on a conflicting rename (target first: %s)", async (reverse) => {
    const from = "/repo/a.txt";
    const to = "/repo/b.txt";
    const order = reverse ? [to, from] : [from, to];
    mocks.readFile.mockResolvedValue({ kind: "text", text: "A", dataUrl: null, truncated: false });
    for (const path of order) {
      await useFilesStore.getState().openFile(path);
      useFilesStore.getState().setFileDirty(path, true);
    }
    const before = useFilesStore.getState();
    before.remapOpenFiles(from, to);
    const after = useFilesStore.getState();
    expect(after.openFiles).toEqual(order);
    expect(after.fileStates).toBe(before.fileStates);
    expect(after.dirtyPaths).toEqual({ [from]: true, [to]: true });
  });

  it.each(["rename", "remove"])("retires pending directory reads on %s", async (action) => {
    const old = "/repo/old";
    const next = "/repo/new";
    const pending = Promise.withResolvers<DirEntry[]>();
    mocks.listDir.mockReturnValueOnce(pending.promise);
    const loading = useFilesStore.getState().toggleCompactDir([old]);
    mocks.listDir.mockResolvedValue([entry("fresh.txt")]);
    if (action === "rename") useFilesStore.getState().remapTreePath(old, next);
    else useFilesStore.getState().removeTreePath(old);
    pending.resolve([entry("stale.txt")]);
    await loading;
    expect(useFilesStore.getState().children[old]).toBeUndefined();
    expect(useFilesStore.getState().loadingDirs).toEqual({});
    expect(mocks.listDir.mock.calls.map(([path]) => path)).toEqual(action === "rename" ? [old, next] : [old]);
    if (action === "rename") expect(useFilesStore.getState().children[next]).toEqual([entry("fresh.txt")]);
  });

  it("restarts a pending encoding read after rename without accepting the old path's result", async () => {
    const from = "/repo/legacy.txt";
    const to = "/repo/renamed.txt";
    const content: FileContent = { kind: "text", text: "", dataUrl: null, truncated: false };
    mocks.readFile.mockResolvedValue({ ...content, text: "中文", encoding: "gbk" });
    useFilesStore.setState({
      openFiles: [from], activeFilePath: from,
      fileStates: { [from]: { path: from, content, loading: false, error: null, loadNonce: 0 } },
    });
    const pending = Promise.withResolvers<FileContent>();
    mocks.readFile.mockReturnValueOnce(pending.promise);
    const first = useFilesStore.getState().reloadFile(from, "gbk");
    useFilesStore.getState().remapTreePath(from, to);
    pending.reject(new Error("old name disappeared"));
    await first;
    expect(mocks.readFile).toHaveBeenLastCalledWith(to, "gbk");
    expect(useFilesStore.getState().fileStates[to]).toMatchObject({
      loading: false, error: null, content: { text: "中文", encoding: "gbk" },
    });
    expect(useFilesStore.getState().fileStates[from]).toBeUndefined();
  });
});
