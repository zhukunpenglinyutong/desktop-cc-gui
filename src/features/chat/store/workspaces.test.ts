import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Workspace, WorkspaceGroup } from "@/lib/ipc";
import { useChatStore } from "../store";

const mocks = vi.hoisted(() => ({
  setWorkspaceGroup: vi.fn(),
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
