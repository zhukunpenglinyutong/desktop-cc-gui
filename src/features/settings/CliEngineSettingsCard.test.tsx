import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { CliVersionStatus } from "@/lib/ipc";
import { CliEngineSettingsCard } from "./CliEngineSettingsCard";
import { CliHeaderActions } from "./CliHeaderActions";
import { CLI_CONFIG_CHANGED_EVENT, type EngineId } from "./providers";
import type { CliConfigState } from "./useCliConfig";

const mocks = vi.hoisted(() => ({
  web: false,
  ipc: {
    cliVersionStatus: vi.fn(),
    getAppSettings: vi.fn(),
    updateAppSettings: vi.fn(),
    getOmpWorkspaceExtensions: vi.fn(),
  },
}));
vi.mock("@/lib/ipc", () => ({ ipc: mocks.ipc }));
vi.mock("@/lib/platform", async (original) => ({
  ...await original<typeof import("@/lib/platform")>(),
  get isWeb() { return mocks.web; },
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const paths = [
  ["pi", "piBin"], ["claude", "claudeBin"], ["codex", "codexBin"], ["codex", "codexHome"],
  ["kimi", "kimiBin"], ["grok", "grokBin"], ["omp", "ompBin"], ["agy", "agyBin"],
  ["opencode", "opencodeBin"], ["qoder", "qoderBin"], ["qoder-cn", "qoderCnBin"],
  ["minimax", "minimaxBin"], ["codebuddy", "codebuddyBin"],
] as const;

function status(engine: EngineId, executablePath: string, localVersion: string): CliVersionStatus {
  return {
    engine, executablePath, localVersion, installed: true, latestVersion: null,
    updateAvailable: false, updateKind: null,
  };
}

let container: HTMLDivElement;
let root: Root;
const changed = vi.fn();

beforeEach(() => {
  mocks.web = false;
  for (const mock of Object.values(mocks.ipc)) mock.mockReset();
  mocks.ipc.getOmpWorkspaceExtensions.mockResolvedValue(false);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  changed.mockClear();
  window.addEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
});

afterEach(async () => {
  window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, changed);
  await act(async () => root.unmount());
  container.remove();
});

async function render(engine: EngineId, field: string) {
  const cli = { t: i18n.t, engine, enabled: true, busy: false, officialActive: true } as CliConfigState;
  mocks.ipc.getAppSettings.mockResolvedValue({ [field]: "/A" });
  mocks.ipc.cliVersionStatus.mockResolvedValue(status(engine, "/A/bin", "1.0.0"));
  await act(async () => root.render(<>
    {!mocks.web && <CliHeaderActions engine={engine} />}
    <CliEngineSettingsCard cli={cli} onEditOfficial={vi.fn()} />
  </>));
  return container.querySelector<HTMLElement>(
    field === "codexHome" ? '[data-setting-anchor="cliHomePath"]' : '[data-setting-anchor="cliBinPath"]',
  )!;
}

async function edit(row: HTMLElement) {
  await act(async () => row.click());
  const input = document.querySelector<HTMLInputElement>('[role="dialog"] input')!;
  expect(input.value).toBe("/A");
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, " /B ");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function click(label: string) {
  const button = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
    .find((b) => b.textContent === label)!;
  expect(button.disabled).toBe(false);
  await act(async () => button.click());
}

describe("saved CLI paths and the shared header status", () => {
  it.each(paths)("refreshes %s after saving and clearing %s", async (engine, field) => {
    const row = await render(engine, field);
    expect(container.textContent).toContain("/A/bin");
    expect(container.textContent).toContain("v1.0.0");
    const next = Promise.withResolvers<CliVersionStatus>();
    mocks.ipc.cliVersionStatus.mockReturnValueOnce(next.promise);
    await edit(row);
    await click(i18n.t("common.confirm"));
    expect(mocks.ipc.updateAppSettings).toHaveBeenCalledExactlyOnceWith({ [field]: "/B" });
    expect(row.textContent).toContain("/B");
    expect(container.textContent).not.toContain("/A/bin");
    expect(container.textContent).not.toContain("v1.0.0");
    await act(async () => next.resolve(status(engine, "/B/bin", "2.0.0")));
    expect(container.textContent).toContain("/B/bin");
    expect(container.textContent).toContain("v2.0.0");

    mocks.ipc.cliVersionStatus.mockResolvedValueOnce(status(engine, "/auto/bin", "3.0.0"));
    await act(async () => row.click());
    await click(i18n.t("settings.cliCustomPathClear"));
    expect(mocks.ipc.updateAppSettings).toHaveBeenLastCalledWith({ [field]: null });
    expect(container.textContent).not.toContain("/B");
    expect(container.textContent).toContain("/auto/bin");
    expect(container.textContent).toContain("v3.0.0");
    expect(mocks.ipc.cliVersionStatus.mock.calls).toEqual([[engine], [engine, true], [engine, true]]);
    expect(changed).toHaveBeenCalledTimes(2);
  });

  it("keeps A on failure or cancel and never refreshes on focus", async () => {
    const row = await render("pi", "piBin");
    mocks.ipc.updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await edit(row);
    await click(i18n.t("common.confirm"));
    expect(document.body.textContent).toContain("write failed");
    await click(i18n.t("common.cancel"));
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(row.textContent).toContain("/A/bin");
    expect(container.textContent).toContain("v1.0.0");
    expect(mocks.ipc.updateAppSettings).toHaveBeenCalledOnce();
    expect(mocks.ipc.cliVersionStatus).toHaveBeenCalledOnce();
    expect(changed).not.toHaveBeenCalled();
  });

  it.each([["pi", "piBin"], ["codex", "codexHome"]] as const)(
    "does not request a desktop path probe for a Web %s save", async (engine, field) => {
      mocks.web = true;
      const row = await render(engine, field);
      if (engine === "codex") expect(container.querySelector('[data-setting-anchor="cliBinPath"]')).toBeNull();
      await edit(row);
      await click(i18n.t("common.confirm"));
      expect(row.textContent).toContain("/B");
      expect(mocks.ipc.cliVersionStatus).not.toHaveBeenCalled();
      expect(changed).toHaveBeenCalledOnce();
    },
  );
});
