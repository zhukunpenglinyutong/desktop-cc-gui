import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Workspace, WorkspaceGroup } from "@/lib/ipc";
import { useChatStore } from "../store";

const mocks = vi.hoisted(() => ({
  setWorkspaceGroup: vi.fn(),
  addWorkspace: vi.fn(),
  listWorkspaces: vi.fn(),
  getAppSettings: vi.fn(),
  updateAppSettings: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({ ipc: mocks }));

function workspace(id: string, groupId: string | null): Workspace {
  return { id, name: id, path: "/" + id, groupId, sortOrder: null, lastOpenedAt: null };
}

describe("workspace groups and archive state", () => {
  const groups: WorkspaceGroup[] = [
    { id: "a", name: "Alpha", sortOrder: 0 },
    { id: "b", name: "Beta", sortOrder: 1 },
  ];
  beforeEach(() => {
    vi.resetAllMocks();
    let settings = { workspaceGroups: groups, archivedWorkspaces: ["other"] };
    mocks.getAppSettings.mockImplementation(async () => settings);
    mocks.updateAppSettings.mockImplementation(async (next: typeof settings) => { settings = next; });
    mocks.setWorkspaceGroup.mockResolvedValue(undefined);
    useChatStore.setState({
      workspaceGroups: groups,
      workspaces: [workspace("first", "a"), workspace("second", "b")],
      archivedWorkspaces: settings.archivedWorkspaces,
    });
  });

  it("preserves an in-flight group creation when reordering", async () => {
    const store = useChatStore.getState();
    const creating = store.createWorkspaceGroup("Delta");
    const reordering = store.reorderWorkspaceGroups(["b", "a"]);
    await Promise.all([creating, reordering]);

    const saved = await mocks.getAppSettings();
    expect(saved.workspaceGroups.map((g: WorkspaceGroup) => g.name)).toEqual(["Beta", "Alpha", "Delta"]);
    expect(useChatStore.getState().workspaceGroups).toEqual(saved.workspaceGroups);
  });

  it("applies a stale drag order to the latest names and remaining group ids", async () => {
    const store = useChatStore.getState();
    await Promise.all([
      store.renameWorkspaceGroup("b", "Bravo"),
      store.deleteWorkspaceGroup("a"),
      store.reorderWorkspaceGroups(["a", "b"]),
    ]);
    expect((await mocks.getAppSettings()).workspaceGroups).toEqual([{ id: "b", name: "Bravo", sortOrder: 0 }]);
    expect(useChatStore.getState().workspaceGroups).toEqual((await mocks.getAppSettings()).workspaceGroups);
  });

  it("reflects committed group writes and finishes deletion even when settings report a warning", async () => {
    const store = useChatStore.getState();
    const persist = mocks.updateAppSettings.getMockImplementation()!;
    mocks.updateAppSettings.mockImplementation(async next => {
      await persist(next);
      throw new Error("rejected settings");
    });
    await expect(store.createWorkspaceGroup("Delta")).rejects.toThrow("rejected settings");
    expect(useChatStore.getState().workspaceGroups.at(-1)?.name).toBe("Delta");
    await expect(store.renameWorkspaceGroup("a", "New")).rejects.toThrow("rejected settings");
    expect(useChatStore.getState().workspaceGroups[0].name).toBe("New");
    await expect(store.deleteWorkspaceGroup("a")).rejects.toThrow("rejected settings");
    expect(useChatStore.getState().workspaceGroups).toEqual((await mocks.getAppSettings()).workspaceGroups);
    expect(useChatStore.getState().workspaces[0].groupId).toBeNull();
    expect(mocks.setWorkspaceGroup).toHaveBeenCalledExactlyOnceWith("first", null);
  });

  it("keeps the last confirmed membership after two rapid failed moves", async () => {
    const store = useChatStore.getState();
    mocks.setWorkspaceGroup.mockRejectedValue(new Error("move failed"));
    const results = await Promise.allSettled([
      store.assignWorkspaceGroup("first", "b"),
      store.assignWorkspaceGroup("first", null),
    ]);
    expect(results.map(r => r.status)).toEqual(["rejected", "rejected"]);
    expect(useChatStore.getState().workspaces[0].groupId).toBe("a");
  });

  it("checks the destination after a pending group deletion and keeps later moves available", async () => {
    const store = useChatStore.getState();
    const deleting = store.deleteWorkspaceGroup("a");
    const moving = store.assignWorkspaceGroup("second", "a");
    await deleting;
    await expect(moving).rejects.toThrow();
    expect(mocks.setWorkspaceGroup).toHaveBeenCalledExactlyOnceWith("first", null);
    await store.assignWorkspaceGroup("first", "b");
    expect(useChatStore.getState().workspaces.map(w => w.groupId)).toEqual(["b", "b"]);
  });

  it("never clears membership when neither the save nor the confirmation read succeeds", async () => {
    const store = useChatStore.getState();
    mocks.updateAppSettings.mockImplementationOnce(async () => {
      mocks.getAppSettings.mockRejectedValueOnce(new Error("read failed"));
      throw new Error("write failed");
    });
    await expect(store.deleteWorkspaceGroup("a")).rejects.toThrow("write failed\nread failed");
    expect(mocks.setWorkspaceGroup).not.toHaveBeenCalled();
    expect(useChatStore.getState().workspaceGroups).toBe(groups);
    expect(useChatStore.getState().workspaces).toBe(store.workspaces);
  });

  it("settles all member removals before the next move, even after a partial failure", async () => {
    useChatStore.setState({ workspaces: [workspace("first", "a"), workspace("second", "a")] });
    const store = useChatStore.getState();
    const blocked = Promise.withResolvers<void>();
    mocks.setWorkspaceGroup.mockRejectedValueOnce(new Error("remove failed")).mockReturnValueOnce(blocked.promise);
    const deleting = expect(store.deleteWorkspaceGroup("a")).rejects.toThrow("remove failed");
    const moving = store.assignWorkspaceGroup("second", "b");
    await vi.waitFor(() => expect(mocks.setWorkspaceGroup).toHaveBeenCalledTimes(2));
    blocked.resolve();
    await deleting;
    await moving;
    expect(useChatStore.getState().workspaceGroups).toEqual([groups[1]]);
    expect(useChatStore.getState().workspaces.map(w => w.groupId)).toEqual(["a", "b"]);
  });

  it("rejects a blank or duplicate group name before persisting", async () => {
    const store = useChatStore.getState();
    await expect(store.createWorkspaceGroup("   ")).rejects.toThrow();
    await expect(store.renameWorkspaceGroup("a", " Beta ")).rejects.toThrow();
    expect(useChatStore.getState().workspaceGroups).toBe(groups);
    expect(mocks.updateAppSettings).not.toHaveBeenCalled();
  });

  it("fails visibly without changing groups or membership when settings cannot be saved", async () => {
    const store = useChatStore.getState();
    mocks.updateAppSettings.mockRejectedValue(new Error("failed to save"));
    await expect(store.createWorkspaceGroup("Test")).rejects.toThrow("failed to save");
    await expect(store.renameWorkspaceGroup("a", "Test")).rejects.toThrow("failed to save");
    await expect(store.reorderWorkspaceGroups(["b", "a"])).rejects.toThrow("failed to save");
    await expect(store.deleteWorkspaceGroup("a")).rejects.toThrow("failed to save");
    expect(useChatStore.getState().workspaceGroups).toBe(groups);
    expect(useChatStore.getState().workspaces).toBe(store.workspaces);
    expect(mocks.setWorkspaceGroup).not.toHaveBeenCalled();
  });

  it("never assigns to a group deleted during directory registration", async () => {
    const store = useChatStore.getState();
    const registration = Promise.withResolvers<void>();
    mocks.addWorkspace.mockReturnValueOnce(registration.promise);
    mocks.listWorkspaces.mockResolvedValueOnce([workspace("new", null)]);
    const adding = store.addWorkspaces(["/new"], "a");
    await store.deleteWorkspaceGroup("a");
    mocks.setWorkspaceGroup.mockClear();
    registration.resolve();
    expect(await adding).toEqual([]);
    expect(mocks.setWorkspaceGroup).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("skips archived directories, uses persisted ids and reports only successful additions", async () => {
    useChatStore.setState({ workspaces: [workspace("other", null)] });
    mocks.addWorkspace.mockResolvedValue(workspace("provisional", null));
    mocks.listWorkspaces.mockResolvedValue([workspace("other", null), workspace("ok", null), workspace("bad", null)]);
    mocks.setWorkspaceGroup.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("move failed"));
    const added = await useChatStore.getState().addWorkspaces(["/other", "/ok", "/bad", "/ok"], "b");
    expect(added).toEqual(["/ok"]);
    expect(mocks.addWorkspace).toHaveBeenCalledTimes(2);
    expect(mocks.listWorkspaces).toHaveBeenCalledTimes(1);
    expect(mocks.setWorkspaceGroup).toHaveBeenCalledWith("ok", "b");
    expect(useChatStore.getState().workspaces.map(w => w.groupId)).toEqual([null, "b", null]);
    expect(useChatStore.getState().actionError).toContain("move failed");
  });

  it("ungroups only the deleted group's current members after reassignment", async () => {
    const store = useChatStore.getState();
    await store.assignWorkspaceGroup("first", "b");
    await store.assignWorkspaceGroup("second", "a");
    mocks.setWorkspaceGroup.mockClear();
    await store.deleteWorkspaceGroup("a");
    expect(mocks.setWorkspaceGroup).toHaveBeenCalledExactlyOnceWith("second", null);
    expect(useChatStore.getState().workspaces).toEqual([workspace("first", "b"), workspace("second", null)]);
    expect(useChatStore.getState().workspaceGroups).toEqual([groups[1]]);
  });

  it("serializes partial archive and restore without dropping groups or unrelated ids", async () => {
    const store = useChatStore.getState();
    await Promise.all([
      store.setWorkspaceArchived(["first", "second"], true),
      store.setWorkspaceArchived("first", false),
    ]);
    expect(useChatStore.getState().archivedWorkspaces).toEqual(["other", "second"]);
    expect(mocks.updateAppSettings).toHaveBeenLastCalledWith({
      workspaceGroups: groups, archivedWorkspaces: ["other", "second"],
    });
  });
});
