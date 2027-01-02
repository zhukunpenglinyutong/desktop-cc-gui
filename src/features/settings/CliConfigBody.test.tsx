import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type * as Platform from "@/lib/platform";

const platform = vi.hoisted(() => ({ isWeb: false }));
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof Platform>()),
  get isWeb() { return platform.isWeb; },
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    cliVersionStatus: vi.fn(async () => ({
      engine: "codex", installed: true, bundled: true, executablePath: "/app/0123456789abcdef/codex.exe",
    })),
    // The bin-path / custom-models rows read AppSettings on mount.
    getAppSettings: vi.fn(async () => ({ customModels: {} })),
    updateAppSettings: vi.fn(async () => {}),
    dshHostStatus: vi.fn(async () => ({ running: false, installed: false })),
    getOmpWorkspaceExtensions: vi.fn(),
    setOmpWorkspaceExtensions: vi.fn(),
    fetchProviderModels: vi.fn(),
  },
}));
// The auth section owns its own ipc state; CliConfigBody only places it.
vi.mock("./PiFamilyAuthSection", () => ({
  PiFamilyAuthSection: () => <div data-testid="pi-auth-section" />,
}));

import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { CliEngineSettingsCard } from "./CliEngineSettingsCard";
import { CliConfigBody } from "./CliConfigBody";
import { ProviderDialog } from "./ProviderDialog";
import type { CliConfigState } from "./useCliConfig";

// React 18's act() requires this flag to be set by the test environment.
declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function makeCli(over: Partial<CliConfigState> = {}): CliConfigState {
  return {
    t: i18n.t,
    config: null,
    engine: "pi",
    error: null,
    notice: null,
    busy: false,
    dialog: null,
    setDialog: () => {},
    pendingDelete: null,
    setPendingDelete: () => {},
    ccStatus: null,
    currentId: "",
    enabled: true,
    entries: [],
    officialActive: true,
    officialEditing: false,
    setOfficialEditing: () => {},
    saveOfficialConfig: () => Promise.resolve(null),
    mutate: vi.fn(),
    activate: () => {},
    saveProvider: () => {},
    confirmDelete: () => {},
    syncCcSwitch: vi.fn(),
    importCcSwitchFile: vi.fn(),
    dismissCcSwitch: () => {},
    ...over,
  } as CliConfigState;
}

describe("CliConfigBody disabled overlay", () => {
  let container: HTMLDivElement;
  let root: Root | null;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = null;
  });

  afterEach(async () => {
    if (root) await act(async () => root?.unmount());
    container.remove();
  });

  async function render(cli: CliConfigState) {
    root = createRoot(container);
    await act(async () => root?.render(<CliConfigBody cli={cli} />));
  }

  function overlay(): HTMLElement | null {
    const text = i18n.t("settings.cliDisabledOverlay");
    const node = Array.from(container.querySelectorAll("p")).find(
      (p) => p.textContent === text,
    );
    return (node?.parentElement as HTMLElement) ?? null;
  }

  it("disabled: overlay keeps config and channels, the auth section is not mounted, the enable switch stays reachable", async () => {
    await render(makeCli({ enabled: false }));

    const mask = overlay();
    expect(mask).not.toBeNull();
    const wrapper = mask!.parentElement!;
    // The mask is absolutely positioned over the wrapper, not inside a card.
    expect(mask!.className).toContain("absolute");
    expect(mask!.className).toContain("inset-0");

    // Config rows stay visible under the mask; the auth section is not even
    // mounted: it reads the CLI's credential store, and a disabled engine
    // must not trigger that (the mask is visual only).
    expect(wrapper.textContent).toContain(i18n.t("settings.cliOfficial"));
    expect(container.querySelector("[data-testid='pi-auth-section']")).toBeNull();
    expect(wrapper.textContent).toContain(i18n.t("settings.cliChannels"));

    // The enable switch sits above the mask, still reachable.
    const enableTitle = i18n.t("settings.cliEnableTitle", { name: "PI CLI" });
    expect(wrapper.textContent).not.toContain(enableTitle);
    expect(container.textContent).toContain(enableTitle);
  });

  it("avoids a DSH host probe until the engine is enabled", async () => {
    vi.mocked(ipc.dshHostStatus).mockClear();
    await render(makeCli({ engine: "dsh", enabled: false }));
    expect(ipc.dshHostStatus).not.toHaveBeenCalled();
    await act(async () => root?.render(<CliConfigBody cli={makeCli({ engine: "dsh" })} />));
    expect(ipc.dshHostStatus).toHaveBeenCalledTimes(1);
  });

  it("enabled: no overlay is rendered", async () => {
    await render(makeCli({ enabled: true }));
    expect(overlay()).toBeNull();
    expect(container.querySelector("[data-testid='pi-auth-section']")).not.toBeNull();
  });
});

describe("CliEngineSettingsCard official edit entry", () => {
  let container: HTMLDivElement;
  let root: Root | null;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = null;
  });

  afterEach(async () => {
    if (root) await act(async () => root?.unmount());
    container.remove();
  });

  async function render(cli: CliConfigState) {
    root = createRoot(container);
    await act(async () => root?.render(<CliConfigBody cli={cli} />));
  }

  function editButton(): HTMLButtonElement {
    const label = i18n.t("settings.cliEdit");
    const button = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === label,
    );
    expect(button).toBeDefined();
    return button as HTMLButtonElement;
  }

  it("file-managed engine: 编辑 stays available while a custom channel is current", async () => {
    await render(makeCli({ engine: "claude", officialActive: false, currentId: "chan-a" }));
    expect(editButton().disabled).toBe(false);
  });

  it("file-managed engine: 编辑 opens the generic editor when 官方配置 is active", async () => {
    const setOfficialEditing = vi.fn();
    await render(makeCli({ engine: "claude", officialActive: true, setOfficialEditing }));
    expect(editButton().disabled).toBe(false);
    await act(async () => editButton().click());
    expect(setOfficialEditing).toHaveBeenCalledWith(true);
  });

  it("does not expose the native file editor on the web", async () => {
    platform.isWeb = true;
    try {
      await render(makeCli({ engine: "codex" }));
      const official = container.querySelector('[data-setting-anchor="cliOfficial"]');
      expect(official).not.toBeNull();
      expect(official?.textContent).not.toContain(i18n.t("settings.cliEdit"));
    } finally {
      platform.isWeb = false;
    }
  });

  it("pi/omp: 编辑 is never gated (files are not cc-gui-managed)", async () => {
    await render(makeCli({ engine: "pi", officialActive: false, currentId: "chan-a" }));
    expect(editButton().disabled).toBe(false);
  });

  it("dsh: no official config row at all (no native config file)", async () => {
    await render(makeCli({ engine: "dsh" }));
    expect(container.textContent).not.toContain(i18n.t("settings.cliOfficial"));
  });

  it("keeps path, home and model rows unavailable when their initial settings read fails", async () => {
    const read = vi.mocked(ipc.getAppSettings);
    read.mockRejectedValue(new Error("settings unavailable"));
    try {
      await render(makeCli({ engine: "codex" }));
      for (const anchor of ["cliBinPath", "cliHomePath", "cliCustomModels"]) {
        const row = container.querySelector<HTMLElement>('[data-setting-anchor="' + anchor + '"]')!;
        expect(row.querySelector('[role="alert"]')?.textContent).toContain("settings unavailable");
        expect(row.getAttribute("role")).toBeNull();
        await act(async () => row.click());
        expect(document.querySelector('[role="dialog"]')).toBeNull();
      }
    } finally {
      read.mockReset();
    }
  });

  it("never writes a partial model map if the latest settings cannot be read", async () => {
    const initial = { customModels: { claude: ["existing"], pi: ["kept"] } };
    const read = vi.mocked(ipc.getAppSettings, { partial: true });
    read.mockResolvedValue(initial);
    vi.mocked(ipc.updateAppSettings).mockClear();
    try {
      await render(makeCli({ engine: "claude" }));
      const row = container.querySelector<HTMLElement>('[data-setting-anchor="cliCustomModels"]')!;
      await act(async () => row.click());
      const button = [...document.querySelectorAll("button")].find((b) => b.textContent === i18n.t("common.confirm"))!;
      read.mockRejectedValueOnce(new Error("read failed"));
      await act(async () => button.click());
      expect(ipc.updateAppSettings).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain("read failed");
      expect(document.body.textContent).toContain("existing");
      const latest = { customModels: { pi: ["newer"] } };
      read.mockResolvedValue(latest);
      await act(async () => button.click());
      expect(ipc.updateAppSettings).toHaveBeenCalledExactlyOnceWith({
        customModels: { claude: ["existing"], pi: ["newer"] },
      });
    } finally {
      read.mockReset();
    }
  });

  it("codex: the executable and config home are distinct, and clearing the override preserves home", async () => {
    vi.mocked(ipc.getAppSettings).mockClear();
    const settings = { codexBin: "/old/codex", codexHome: "/my/home", customModels: {} };
    vi.mocked(ipc.getAppSettings).mockResolvedValue(settings as Awaited<ReturnType<typeof ipc.getAppSettings>>);
    try {
      await render(makeCli({ engine: "codex" }));
      expect(ipc.getAppSettings).toHaveBeenCalledTimes(1);
      const bin = container.querySelector<HTMLElement>('[data-setting-anchor="cliBinPath"]')!;
      const home = container.querySelector('[data-setting-anchor="cliHomePath"]')!;
      expect(home.textContent).toContain(i18n.t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex }));
      expect(home.textContent).toContain("/my/home");
      expect(bin.textContent).toContain(i18n.t("settings.cliCustomPath", { name: CLI_DISPLAY_NAMES.codex }));
      await act(async () => bin.click());
      const clear = [...document.querySelectorAll("button")].find(b => b.textContent === i18n.t("settings.cliCustomPathClear"));
      await act(async () => clear!.click());
      expect(ipc.updateAppSettings).toHaveBeenCalledWith({ ...settings, codexBin: null });
      expect(ipc.cliVersionStatus).toHaveBeenCalledWith("codex", true);
      expect(bin.textContent).toContain("/app/0123456789abcdef/codex.exe");
    } finally {
      vi.mocked(ipc.getAppSettings).mockReset();
    }
  });

  it("claude: does not show a Codex config-home row", async () => {
    await render(makeCli({ engine: "claude" }));
    expect(container.textContent).not.toContain(
      i18n.t("settings.cliCustomHome", { name: CLI_DISPLAY_NAMES.codex }),
    );
  });
});

describe("workspace extension switches", () => {
  let container: HTMLDivElement;
  let root: Root;
  const read = vi.mocked(ipc.getOmpWorkspaceExtensions);
  const write = vi.mocked(ipc.setOmpWorkspaceExtensions);

  beforeEach(() => {
    platform.isWeb = false;
    read.mockReset().mockResolvedValue(false);
    write.mockReset().mockImplementation(async (enabled) => enabled);
    vi.mocked(ipc.updateAppSettings).mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  async function render(over: Partial<CliConfigState> = {}) {
    await act(async () => root.render(<CliEngineSettingsCard cli={makeCli(over)} onEditOfficial={() => {}} />));
  }

  function toggle() {
    return container.querySelector<HTMLInputElement>('[data-setting-anchor="cliWorkspaceExtensions"] input[role="switch"]')!;
  }

  it("persists OMP separately from app settings and reads it on remount", async () => {
    await render({ engine: "omp" });
    expect(toggle().checked).toBe(false);
    await act(async () => toggle().click());
    expect(write).toHaveBeenCalledWith(true);
    expect(toggle().checked).toBe(true);
    await render({ engine: "pi" });
    read.mockResolvedValueOnce(true);
    await render({ engine: "omp" });
    expect(toggle().checked).toBe(true);
    await act(async () => toggle().click());
    expect(write).toHaveBeenLastCalledWith(false);
    expect(toggle().checked).toBe(false);
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  });

  it("disables pending saves and allows retry after a rejected write", async () => {
    const pending = Promise.withResolvers<boolean>();
    write.mockReturnValueOnce(pending.promise);
    await render({ engine: "omp" });
    await act(async () => toggle().click());
    expect(toggle().disabled).toBe(true);
    expect(toggle().checked).toBe(false);
    await act(async () => pending.reject(new Error("read-only")));
    expect(toggle().disabled).toBe(false);
    expect(toggle().checked).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t("settings.cliWorkspaceExtensionsSaveFailed"));
    await act(async () => toggle().click());
    expect(toggle().checked).toBe(true);
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it("shows the committed state after losing the write reply", async () => {
    await render({ engine: "omp" });
    write.mockRejectedValueOnce(new Error("no reply"));
    read.mockResolvedValueOnce(true);
    await act(async () => toggle().click());
    expect(toggle().checked).toBe(true);
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it.each([true, false])("shows the committed value %s when a change was declined", async (committed) => {
    read.mockResolvedValue(committed);
    await render({ engine: "omp" });
    write.mockResolvedValueOnce(committed);
    await act(async () => toggle().click());
    expect(write).toHaveBeenCalledWith(!committed);
    expect(toggle().checked).toBe(committed);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t("settings.cliWorkspaceExtensionsSaveFailed"));
  });

  it("does not change a newly mounted switch when a previous load finishes", async () => {
    const pending = Promise.withResolvers<boolean>();
    read.mockReturnValueOnce(pending.promise);
    await render({ engine: "omp" });
    expect(toggle().disabled).toBe(true);
    await act(async () => toggle().click());
    expect(write).not.toHaveBeenCalled();
    await render({ engine: "pi" });
    await render({ engine: "omp" });
    await act(async () => pending.resolve(true));
    expect(toggle().disabled).toBe(false);
    expect(toggle().checked).toBe(false);
  });

  it.each(["initial", "readback"])("shows an unknown state on %s read failure", async (phase) => {
    if (phase === "readback") {
      await render({ engine: "omp" });
      write.mockRejectedValueOnce(new Error("no reply"));
    }
    read.mockRejectedValueOnce(new Error("unavailable"));
    if (phase === "readback") await act(async () => toggle().click());
    else await render({ engine: "omp" });
    expect(toggle().disabled).toBe(true);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t("settings.cliWorkspaceExtensionsUnknown"));
    await act(async () => toggle().click());
    expect(write).toHaveBeenCalledTimes(phase === "readback" ? 1 : 0);
  });

  it.each([{ enabled: false }, { busy: true }])("blocks keyboard or pointer changes when the CLI is unavailable: %j", async (over) => {
    await render({ engine: "omp", ...over });
    expect(toggle().disabled).toBe(true);
    await act(async () => toggle().click());
    expect(write).not.toHaveBeenCalled();
  });

  it("omits the OMP permission on Web without reading it", async () => {
    platform.isWeb = true;
    await render({ engine: "omp" });
    expect(toggle()).toBeNull();
    expect(read).not.toHaveBeenCalled();
  });

  it("does not offer the workspace-scoped Pi trust action as a global switch", async () => {
    await render({ engine: "pi" });
    expect(toggle()).toBeNull();
  });

  it("does not offer the extension switch for unrelated engines", async () => {
    await render({ engine: "claude" });
    expect(toggle()).toBeNull();
  });
});

describe("Antigravity (agy) gateway channel UI", () => {
  let container: HTMLDivElement;
  let root: Root | null;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    if (root) await act(async () => root?.unmount());
    container.remove();
  });

  it("renders GenAI and OpenAI protocol badges on agy channel rows", async () => {
    const cli = makeCli({
      engine: "agy",
      entries: [
        {
          id: "gw-genai",
          name: "Native GW",
          remark: "",
          baseUrl: "https://genai.example",
          apiKey: "sk-1",
          model: "",
          wireProtocol: "genai",
          raw: { wireProtocol: "genai" },
        },
        {
          id: "gw-openai",
          name: "Compat GW",
          remark: "",
          baseUrl: "https://openai.example",
          apiKey: "sk-2",
          model: "deepseek-r1",
          wireProtocol: "openai",
          raw: { wireProtocol: "openai" },
        },
      ],
    });
    await act(async () => root!.render(<CliConfigBody cli={cli} />));
    expect(container.textContent).toContain("Native GW");
    expect(container.textContent).toContain("GenAI");
    expect(container.textContent).toContain("Compat GW");
    expect(container.textContent).toContain("OpenAI");
  });

  it("renders agy wire protocol selector in ProviderDialog, sets dialog aria-label, and switches selection", async () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    const onSubmit = vi.fn();
    await act(async () =>
      root!.render(
        <ProviderDialog
          engine="agy"
          title="Add agy"
          initial={{
            name: "GW",
            remark: "",
            baseUrl: "https://gw.example",
            apiKey: "sk-1",
            model: "",
            settingsJson: "",
            configToml: "",
            authJson: "",
            wireProtocol: "genai",
            models: ["gemini-2.5-pro"],
          }}
          onSubmit={onSubmit}
          onCancel={() => {}}
        />,
      ),
    );
    const dialog = document.querySelector('[role="dialog"]');
    expect(dialog?.getAttribute("aria-label")).toBe("Add agy");
    const titleWarnings = warnSpy.mock.calls.filter((args) =>
      String(args[0] ?? "").includes("aria-label"),
    );
    expect(titleWarnings).toHaveLength(0);
    warnSpy.mockRestore();

    const buttons = Array.from(document.querySelectorAll("button"));
    const genaiBtn = buttons.find((b) =>
      b.textContent?.includes(i18n.t("settings.cliWireProtocolGenai")),
    )!;
    const openaiBtn = buttons.find((b) =>
      b.textContent?.includes(i18n.t("settings.cliWireProtocolOpenai")),
    )!;
    expect(genaiBtn.getAttribute("aria-pressed")).toBe("true");
    expect(openaiBtn.getAttribute("aria-pressed")).toBe("false");
    expect(document.body.textContent).toContain(
      i18n.t("settings.cliSavedModelsCount", { count: 1 }),
    );

    await act(async () => openaiBtn.click());
    expect(genaiBtn.getAttribute("aria-pressed")).toBe("false");
    expect(openaiBtn.getAttribute("aria-pressed")).toBe("true");

    const confirmBtn = buttons.find((b) => b.textContent?.trim() === i18n.t("common.confirm"))!;
    await act(async () => confirmBtn.click());
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit.mock.calls[0][0]).toMatchObject({
      wireProtocol: "openai",
      models: [],
    });
  });

  it("disables confirm while fetching models and renders http_fallback warning", async () => {
    const pending = Promise.withResolvers<{
      models: string[];
      endpoint: string;
      source?: "cli" | "http_fallback";
    }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(pending.promise);

    await act(async () =>
      root!.render(
        <ProviderDialog
          engine="agy"
          title="Add agy"
          initial={{
            name: "GW",
            remark: "",
            baseUrl: "https://gw.example",
            apiKey: "sk-1",
            model: "",
            settingsJson: "",
            configToml: "",
            authJson: "",
            wireProtocol: "genai",
            models: [],
          }}
          onSubmit={vi.fn()}
          onCancel={() => {}}
        />,
      ),
    );

    const findButton = (text: string) =>
      Array.from(document.querySelectorAll("button")).find(
        (b) => b.textContent?.trim() === text,
      )!;
    const fetchBtn = findButton(i18n.t("settings.cliFetchModels"));
    const confirmBtn = findButton(i18n.t("common.confirm"));
    expect(confirmBtn.disabled).toBe(false);

    await act(async () => fetchBtn.click());
    expect(confirmBtn.disabled).toBe(true);

    await act(async () => {
      pending.resolve({
        models: ["gemini-2.5-pro"],
        endpoint: "https://gw.example/v1beta/models",
        source: "http_fallback",
      });
    });
    expect(confirmBtn.disabled).toBe(false);
    expect(document.body.textContent).toContain(
      i18n.t("settings.cliFetchModelsHttpFallback"),
    );
  });
});
