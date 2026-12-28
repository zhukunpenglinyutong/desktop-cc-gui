import { beforeEach, expect, it, vi } from "vitest";
import { useChatStore } from "@/features/chat/store";
import { useFileTreePreferencesStore } from "@/features/files/tree-preferences";
import { useBetaFeaturesStore } from "./beta-features";

const ipc = vi.hoisted(() => ({
  getAppSettings: vi.fn(),
  updateAppSettings: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc }));

let disk: Record<string, unknown>;
beforeEach(() => {
  vi.resetAllMocks();
  disk = { theme: "dark", betaFeatures: { existing: true } };
  ipc.getAppSettings.mockImplementation(async () => structuredClone(disk));
  ipc.updateAppSettings.mockImplementation(async (next) => { disk = next; });
  useChatStore.setState({ archivedWorkspaces: [] });
  useFileTreePreferencesStore.setState({ hideIgnored: false });
  useBetaFeaturesStore.setState({ features: { existing: true } });
});

function permutations(items: number[]): number[][] {
  if (items.length === 0) return [[]];
  return items.flatMap(i => permutations(items.filter(j => j !== i)).map(tail => [i, ...tail]));
}

it.each(permutations([0, 1, 2, 3]).map(order => ({ order })))(
  "merges synchronous edits across settings writers in order $order",
  async ({ order }) => {
    const actions = [
      () => useChatStore.getState().setWorkspaceArchived("one", true),
      () => useFileTreePreferencesStore.getState().setHideIgnored(true),
      () => useChatStore.getState().setCodexServiceTier("priority"),
      () => useBetaFeaturesStore.getState().setFeature("newBrowser", true),
    ];
    await Promise.all(order.map(i => actions[i]()));
    expect(disk).toEqual({
      theme: "dark",
      archivedWorkspaces: ["one"],
      fileTreeHideIgnored: true,
      codexServiceTier: "priority",
      betaFeatures: { existing: true, newBrowser: true },
    });
    expect(ipc.updateAppSettings).toHaveBeenCalledTimes(4);
  },
);

it("a failed tree edit cannot block or overwrite a later workspace edit", async () => {
  ipc.updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
  const first = useFileTreePreferencesStore.getState().setHideIgnored(true);
  const second = useChatStore.getState().setWorkspaceArchived("one", true);
  await expect(first).rejects.toThrow("write failed");
  await second;
  expect(disk).toEqual({ theme: "dark", betaFeatures: { existing: true }, archivedWorkspaces: ["one"] });
  expect(useFileTreePreferencesStore.getState().hideIgnored).toBe(false);
});

it.each([2, 3])("keeps the last saved beta flag across %i rapid edits", async (count) => {
  ipc.updateAppSettings.mockRejectedValueOnce(new Error("disk full"));
  if (count === 2) ipc.updateAppSettings.mockRejectedValueOnce(new Error("disk full"));
  const store = useBetaFeaturesStore.getState();
  const edits = [true, false, true].slice(0, count).map(value => store.setFeature("newBrowser", value));
  expect(useBetaFeaturesStore.getState().features.newBrowser).toBe(count === 3);
  const results = await Promise.allSettled(edits);
  expect(results.filter(result => result.status === "rejected")).toHaveLength(count === 2 ? 2 : 1);
  expect(useBetaFeaturesStore.getState().features).toEqual(disk.betaFeatures);
});
