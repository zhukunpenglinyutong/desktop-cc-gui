// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { PetRuntime } from "./PetRuntime";

const fakes = vi.hoisted(() => ({
  refreshAppSettings: vi.fn(),
  setPetState: vi.fn().mockResolvedValue(undefined),
  dispose: vi.fn(),
  onChange: () => {},
  derive: vi.fn(() => []),
}));
vi.mock("@/lib/ipc", () => ({ ipc: fakes }));
vi.mock("@/lib/transport", () => ({
  listen: async (_: string, fn: () => void) => {
    fakes.onChange = fn;
    return fakes.dispose;
  },
}));
vi.mock("./pet-state", () => ({ derivePetStates: fakes.derive }));
vi.mock("@/features/chat/store", () => ({ useChatStore: { getState: vi.fn(), subscribe: () => vi.fn() } }));
vi.mock("@/features/mission/store", () => ({ useMissionStore: { getState: vi.fn(), subscribe: () => vi.fn() } }));
vi.mock("@/features/mission/runtime", () => ({ ensureMissionPersistenceLoaded: vi.fn() }));

it("ignores a late enable after disable and refreshes the same state on re-enable", async () => {
  const root = createRoot(document.createElement("div"));
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  try {
    const slow = Promise.withResolvers<{ petEnabled: boolean }>();
    fakes.refreshAppSettings.mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce({ petEnabled: false })
      .mockResolvedValueOnce({ petEnabled: true })
      .mockResolvedValueOnce({ petEnabled: false })
      .mockResolvedValueOnce({ petEnabled: true });
    await act(async () => root.render(<PetRuntime />));
    await act(async () => fakes.onChange());
    await act(async () => slow.resolve({ petEnabled: true }));
    expect(fakes.derive).not.toHaveBeenCalled();
    for (let i = 0; i < 3; i++) await act(async () => fakes.onChange());
    expect(fakes.setPetState).toHaveBeenCalledTimes(2);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
  expect(fakes.dispose).toHaveBeenCalledTimes(1);
});
