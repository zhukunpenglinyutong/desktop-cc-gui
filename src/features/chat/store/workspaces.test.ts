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
