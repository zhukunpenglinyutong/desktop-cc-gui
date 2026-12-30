import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const ipcMock = vi.hoisted(() => ({
  gitBranches: vi.fn(),
  gitCommit: vi.fn(),
  gitInit: vi.fn(),
  gitStage: vi.fn(),
  gitStatus: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({ ipc: ipcMock }));
vi.mock("@/features/files/store", () => ({
  useFilesStore: { getState: () => ({ refreshTree: vi.fn().mockResolvedValue(undefined) }) },
}));

import { useGitStore } from "./store";

const freshStatus = { branch: "main", staged: [], unstaged: [], untracked: [] };

describe("git store init", () => {
  beforeEach(() => {
    useGitStore.setState({
      statusByWorkspace: {},
      notRepoByWorkspace: { "/plain": true },
      errorByWorkspace: {},
      fetchedAtByWorkspace: { "/plain": Date.now() },
    });
  });

  afterEach(() => {
    vi.resetAllMocks();
  });

  it("deduplicates concurrent reads of one repository and isolates another repository’s error", async () => {
    let finish!: (value: typeof freshStatus) => void;
    ipcMock.gitStatus.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    ipcMock.gitStatus.mockRejectedValueOnce(new Error("other failed"));
    const { refresh } = useGitStore.getState();
    const first = refresh("/one", true);
    const duplicate = refresh("/one", true);
    expect(duplicate).toBe(first);
    await refresh("/other", true);
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
    finish(freshStatus);
    await first;

    const state = useGitStore.getState();
    expect(state.statusByWorkspace["/one"]).toEqual(freshStatus);
    expect(state.errorByWorkspace["/one"]).toBeNull();
    expect(state.errorByWorkspace["/other"]).toContain("other failed");
    expect(state.statusByWorkspace["/other"]).toBeUndefined();
    await refresh("/one");
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
  });

  it("leaves the non-repo state with fresh status by the time it resolves", async () => {
    let resolveStatus!: (status: typeof freshStatus) => void;
    ipcMock.gitInit.mockResolvedValue(undefined);
    ipcMock.gitStatus.mockReturnValue(new Promise((done) => { resolveStatus = done; }));

    let settled = false;
    const pending = useGitStore.getState().init("/plain").then(() => { settled = true; });
    await vi.waitFor(() => expect(ipcMock.gitStatus).toHaveBeenCalled());
    // Still busy while status is in flight: the panel would otherwise
    // re-enable the init button over a not-yet-refreshed NOT_A_REPO body.
    expect(settled).toBe(false);
    resolveStatus(freshStatus);
    await pending;

    expect(ipcMock.gitInit).toHaveBeenCalledWith("/plain");
    // The TTL from the NOT_A_REPO probe must not short-circuit the refresh,
    // and the follow-up join must reuse runMutation's request.
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(1);
    const state = useGitStore.getState();
    expect(state.notRepoByWorkspace["/plain"]).toBe(false);
    expect(state.statusByWorkspace["/plain"]).toEqual(freshStatus);
  });

  it("finishes init without waiting for an older probe and ignores its late NOT_A_REPO", async () => {
    const probe = Promise.withResolvers<never>();
    ipcMock.gitInit.mockResolvedValue(undefined);
    ipcMock.gitStatus.mockReturnValueOnce(probe.promise).mockResolvedValue(freshStatus);

    const stale = useGitStore.getState().refresh("/plain", true);
    let initialized = false;
    const pending = useGitStore.getState().init("/plain").then(() => { initialized = true; });
    // Only the older probe is still blocked by the next event-loop turn.
    await new Promise((done) => setTimeout(done, 0));
    expect.soft(initialized).toBe(true);
    probe.reject("NOT_A_REPO");
    await Promise.all([stale, pending]);

    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
    expect(useGitStore.getState().notRepoByWorkspace["/plain"]).toBe(false);
    expect(useGitStore.getState().statusByWorkspace["/plain"]).toEqual(freshStatus);
  });

  it("rethrows a failed init and keeps the non-repo state", async () => {
    ipcMock.gitInit.mockRejectedValue("not a directory: /plain");
    ipcMock.gitStatus.mockRejectedValue("NOT_A_REPO");

    await expect(useGitStore.getState().init("/plain")).rejects.toBe("not a directory: /plain");

    await vi.waitFor(() => expect(ipcMock.gitStatus).toHaveBeenCalled());
    expect(useGitStore.getState().notRepoByWorkspace["/plain"]).toBe(true);
  });
});

describe("git store mutations", () => {
  beforeEach(() => {
    useGitStore.setState({
      statusByWorkspace: {},
      notRepoByWorkspace: {},
      errorByWorkspace: {},
      fetchedAtByWorkspace: {},
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.resetAllMocks();
  });

  it("reads status again when a refresh from before the mutation was still in flight", async () => {
    const before = { ...freshStatus, unstaged: [{ path: "a.ts", status: "modified" }] };
    const after = { ...freshStatus, staged: [{ path: "a.ts", status: "modified" }] };
    const old = Promise.withResolvers<typeof before>();
    ipcMock.gitStatus.mockReturnValueOnce(old.promise).mockResolvedValue(after);
    ipcMock.gitStage.mockResolvedValue(undefined);

    // A slow manual refresh is still running when the user stages a file.
    const stale = useGitStore.getState().refresh("/repo", true);
    await useGitStore.getState().stage("/repo", ["a.ts"]);
    await vi.waitFor(() => expect(useGitStore.getState().statusByWorkspace["/repo"]).toEqual(after));
    old.resolve(before);
    await stale;
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
    expect(useGitStore.getState().statusByWorkspace["/repo"]).toEqual(after);
  });

  it.each(["success", "error"])("ignores a superseded %s while the new read is pending", async (result) => {
    const path = "/slow-" + result;
    const old = Promise.withResolvers<typeof freshStatus>();
    const current = Promise.withResolvers<typeof freshStatus>();
    ipcMock.gitStatus.mockReturnValueOnce(old.promise).mockReturnValueOnce(current.promise);
    ipcMock.gitStage.mockResolvedValue(undefined);
    const { refresh, stage } = useGitStore.getState();
    const stale = refresh(path, true);
    await stage(path, ["a.ts"]);
    const pending = refresh(path, true);

    const finished = vi.fn();
    void stale.then(finished);
    if (result === "success") old.resolve({ ...freshStatus, branch: "outdated" });
    else old.reject("old error");
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(finished).not.toHaveBeenCalled();
    const state = useGitStore.getState();
    expect(state.statusByWorkspace[path]).toBeUndefined();
    expect(state.errorByWorkspace[path] ?? null).toBeNull();
    expect(state.fetchedAtByWorkspace[path]).toBeFalsy();
    // An obsolete request's cleanup cannot evict its replacement.
    expect(refresh(path, true)).toBe(pending);
    current.resolve(freshStatus);
    await Promise.all([pending, stale]);
    expect(finished).toHaveBeenCalledOnce();
    expect(useGitStore.getState().statusByWorkspace[path]).toEqual(freshStatus);
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
  });

  it("surfaces a failed second write and its status error, then allows a retry without disturbing other repos", async () => {
    const other = Promise.withResolvers<typeof freshStatus>();
    const first = Promise.withResolvers<typeof freshStatus>();
    ipcMock.gitStatus
      .mockReturnValueOnce(other.promise)
      .mockReturnValueOnce(first.promise)
      .mockRejectedValueOnce("status failed")
      .mockResolvedValue(freshStatus);
    ipcMock.gitStage.mockResolvedValueOnce(undefined).mockRejectedValueOnce("stage failed");
    const { refresh, stage } = useGitStore.getState();
    const unrelated = refresh("/other", true);
    await stage("/writes", ["a.ts"]);
    const stale = refresh("/writes", true);
    await expect(stage("/writes", ["b.ts"])).rejects.toBe("stage failed");
    await vi.waitFor(() => expect(useGitStore.getState().errorByWorkspace["/writes"]).toBe("status failed"));
    first.resolve(freshStatus);
    await stale;
    expect(useGitStore.getState().statusByWorkspace["/writes"]).toBeUndefined();
    expect(useGitStore.getState().errorByWorkspace["/writes"]).toBe("status failed");
    expect(refresh("/other", true)).toBe(unrelated);
    other.resolve({ ...freshStatus, branch: "other" });
    await unrelated;
    await refresh("/writes", true);
    const state = useGitStore.getState();
    expect(state.statusByWorkspace["/other"]?.branch).toBe("other");
    expect(state.statusByWorkspace["/writes"]).toEqual(freshStatus);
    expect(state.errorByWorkspace["/writes"]).toBeNull();
  });

  it("times out a stuck status read and lets a successful retry win over its late result", async () => {
    vi.useFakeTimers();
    const stuck = Promise.withResolvers<typeof freshStatus>();
    ipcMock.gitStatus.mockReturnValueOnce(stuck.promise).mockResolvedValue(freshStatus);
    const { refresh } = useGitStore.getState();
    const pending = refresh("/timeout", true);
    await vi.advanceTimersByTimeAsync(59_999);
    expect(refresh("/timeout", true)).toBe(pending);
    await vi.advanceTimersByTimeAsync(1);
    expect(useGitStore.getState().errorByWorkspace["/timeout"]).toMatch(/tim(?:e|ed) ?out/i);
    await pending;
    await refresh("/timeout", true);
    stuck.resolve({ ...freshStatus, branch: "old" });
    await vi.advanceTimersByTimeAsync(0);
    expect(ipcMock.gitStatus).toHaveBeenCalledTimes(2);
    expect(useGitStore.getState().statusByWorkspace["/timeout"]).toEqual(freshStatus);
    expect(useGitStore.getState().errorByWorkspace["/timeout"]).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("retains a valid branch list requested before staging", async () => {
    const branches = Promise.withResolvers<{ name: string; isRemote: boolean }[]>();
    ipcMock.gitBranches.mockReturnValueOnce(branches.promise);
    ipcMock.gitStage.mockResolvedValue(undefined);
    ipcMock.gitStatus.mockResolvedValue(freshStatus);
    const { loadBranches, stage } = useGitStore.getState();
    const pending = loadBranches("/repo");
    await stage("/repo", ["a.ts"]);
    const list = [{ name: "main", isRemote: false }];
    branches.resolve(list);
    await pending;
    expect(useGitStore.getState().branchesByWorkspace["/repo"]).toEqual(list);
  });

  it("ignores a late NOT_A_REPO from a branch lookup started before init", async () => {
    const branches = Promise.withResolvers<never>();
    ipcMock.gitBranches.mockReturnValueOnce(branches.promise);
    ipcMock.gitInit.mockResolvedValue(undefined);
    ipcMock.gitStatus.mockResolvedValue(freshStatus);
    const { loadBranches, init } = useGitStore.getState();
    const stale = loadBranches("/new");
    await init("/new");
    branches.reject("NOT_A_REPO");
    await stale;
    expect(useGitStore.getState().notRepoByWorkspace["/new"]).toBe(false);
    expect(useGitStore.getState().statusByWorkspace["/new"]).toEqual(freshStatus);
  });

  it("excludes same-repo writes during auto-stage and releases the guard after commit", async () => {
    const staging = Promise.withResolvers<void>();
    ipcMock.gitStage.mockReturnValueOnce(staging.promise).mockResolvedValue(undefined);
    ipcMock.gitCommit.mockResolvedValue("sha");
    ipcMock.gitStatus.mockResolvedValue(freshStatus);
    const { commit, stage } = useGitStore.getState();
    const selected = { branch: "main", files: ["a.ts"] };
    const committing = commit("/one", "message", { ...selected, toStage: selected.files, toUnstage: [] });
    expect(ipcMock.gitStage).toHaveBeenCalledWith("/one", ["a.ts"]);
    await expect(stage("/one", ["b.ts"])).rejects.toThrow("GIT_WRITE_BUSY");
    await stage("/two", ["c.ts"]);
    expect(ipcMock.gitStage.mock.calls).toEqual([["/one", ["a.ts"]], ["/two", ["c.ts"]]]);
    expect(ipcMock.gitCommit).not.toHaveBeenCalled();
    staging.resolve();
    await expect(committing).resolves.toBe("sha");
    expect(ipcMock.gitCommit).toHaveBeenCalledWith("/one", "message", selected);
    await stage("/one", ["b.ts"]);
    expect(ipcMock.gitStage).toHaveBeenLastCalledWith("/one", ["b.ts"]);
  });
});
