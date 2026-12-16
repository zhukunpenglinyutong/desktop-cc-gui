import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useChatStore, sessionKey } from "../store";
import { EMPTY_SESSION } from "../store/stream";
import { useTabModelDisplay } from "./use-tab-model-display";
import { useEngineModels } from "./use-engine-models";
import { ipc, type CliConfig, type EngineInfo } from "@/lib/ipc";
import { handleEngineEvents } from "../store/engine-events";
import { CliMenu } from "@/components/application/ai-chat/cli-menu";

vi.mock("@/lib/ipc", () => ({ ipc: {
  sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: "s-1" })),
  rememberSessionModel: vi.fn(async () => {}),
  loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
  getCliConfig: vi.fn(async () => ({})),
  getAppSettings: vi.fn(async () => ({})),
  listEngineModels: vi.fn(async () => ({ models: [], authoritative: false })),
} }));

// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const WS = "/ws";
const SID = "s-1";
const KEY = sessionKey("omp", SID, WS);
const ENGINE_DEFAULT = { omp: "medium" as const };

/** Reads the picker's inputs straight off the store, the way the composer does. */
function Probe() {
  const active = useChatStore((s) => s.active);
  const activeEngine = useChatStore((s) => s.activeEngine);
  const key = active
    ? sessionKey(active.engine, active.sessionId, active.workspacePath)
    : "";
  const { displayEfforts } = useTabModelDisplay({
    active,
    activeEngine,
    sessionKey: key,
    models: {},
    efforts: ENGINE_DEFAULT,
    providers: {},
  });
  return (
    <span data-testid="effort">{displayEfforts[activeEngine] ?? ""}</span>
  );
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: false, media: query, onchange: null,
    addEventListener: () => {}, removeEventListener: () => {},
    addListener: () => {}, removeListener: () => {}, dispatchEvent: () => false,
  }));
  localStorage.clear();
  vi.mocked(ipc.getCliConfig).mockResolvedValue({} as CliConfig);
  useChatStore.setState({ sessions: [], workspaces: [], models: {}, providers: {}, workspaceModels: {}, bySession: {} });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

const ENGINES = [{ id: "omp", enabled: true, available: true }] as EngineInfo[];
const noPin = async () => {};
function ModelProbe() {
  const state = useChatStore();
  const display = useTabModelDisplay({ active: state.active, activeEngine: state.activeEngine,
    sessionKey: KEY, models: state.models, providers: state.providers, efforts: {} });
  const menu = useEngineModels(ENGINES, state.models, noPin, state.activeEngine,
    display.displayProviders, state.active?.workspacePath, display.requestModels, state.providers);
  return <>
    <span data-testid="model" data-channel={display.displayProviders.omp}>{display.displayModels.omp}|{menu.selectedModels.omp}|{menu.modelResets.omp ?? ""}</span>
    <CliMenu
      options={[{ id: "omp", label: "OMP", available: true }]}
      value="omp"
      onChange={() => {}}
      modelsByEngine={menu.modelsByEngine}
      models={menu.selectedModels}
      onModelChange={() => {}}
      efforts={{}}
      onEffortChange={() => {}}
      channelsByEngine={menu.channelsByEngine}
      selectedChannels={menu.selectedChannels}
      onChannelChange={() => {}}
      ompServiceTier={null}
      onOmpServiceTierChange={async () => {}}
      codexServiceTier={null}
      onCodexServiceTierChange={async () => {}}
    />
  </>;
}

async function openEngineFlyout(): Promise<HTMLElement> {
  const picker = container.querySelector<HTMLButtonElement>("button")!;
  await act(async () => picker.click());
  const engineRow = document.querySelector<HTMLButtonElement>('[role="dialog"] button[aria-pressed]')!;
  await act(async () => engineRow.click());
  let flyout: HTMLElement | null = null;
  await vi.waitFor(() => {
    flyout = document.querySelector<HTMLElement>("[data-engine-flyout]");
    expect(flyout).not.toBeNull();
    expect(flyout?.querySelector('[role="radio"]')).not.toBeNull();
  });
  return flyout!;
}

function RequestModelPicker({ onSend }: { onSend: (model: string | null) => void }) {
  const state = useChatStore();
  const display = useTabModelDisplay({ active: state.active, activeEngine: state.activeEngine,
    sessionKey: KEY, models: state.models, providers: state.providers, efforts: {} });
  const menu = useEngineModels(ENGINES, state.models, noPin, state.activeEngine,
    display.displayProviders, state.active?.workspacePath, display.requestModels, state.providers);
  const chooseModel = (_engine: string, model: string) => {
    const current = useChatStore.getState();
    const session = current.bySession[KEY];
    useChatStore.setState({ bySession: { ...current.bySession,
      [KEY]: { ...session, requestedModel: model, activeModel: model } } });
    onSend(useChatStore.getState().bySession[KEY].requestedModel ?? null);
  };
  return <>
    <span data-testid="model-state">{display.displayModels.omp}|{menu.selectedModels.omp}</span>
    <CliMenu
      options={ENGINES.map(({ id }) => ({ id, label: id, available: true }))}
      value="omp" onChange={() => {}}
      modelsByEngine={menu.modelsByEngine} models={menu.selectedModels}
      onModelChange={chooseModel} efforts={{}} onEffortChange={() => {}}
      channelsByEngine={menu.channelsByEngine} selectedChannels={menu.selectedChannels}
      onChannelChange={() => {}} ompServiceTier={null} onOmpServiceTierChange={async () => {}}
      codexServiceTier={null} onCodexServiceTierChange={async () => {}}
    />
  </>;
}

it("keeps a relay response alias out of the picker and whitelist reset through real model events", async () => {
  const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
  vi.mocked(ipc.getCliConfig).mockResolvedValue({ omp: { current: "relay", providers: {
    relay: { name: "Relay", models: ["first-model", "request-model"] },
  } } } as unknown as CliConfig);
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: "omp", providers: { omp: "relay" },
    bySession: { [KEY]: { ...EMPTY_SESSION, activeProvider: "relay", requestedModel: "request-model", activeModel: "request-model" } } });
  await act(async () => root.render(<ModelProbe />));
  await act(async () => {
    handleEngineEvents([{ engine: "omp", sessionId: SID, runId: "alias-run", seq: 1, kind: "model", data: "served-alias" }], {
      set: useChatStore.setState, get: useChatStore.getState, drainQueue: () => {},
      markUnseenIfBackground: () => {}, upsertSessionMeta: () => {},
    });
  });
  expect(container.querySelector("[data-testid='model']")?.textContent).toBe("request-model|request-model|");
  expect(useChatStore.getState().bySession[KEY].reportedModel).toBe("served-alias");
});

it("displays the remembered history model while keeping the request model selected", async () => {
  const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
  vi.mocked(ipc.getCliConfig).mockResolvedValue({ omp: { current: "relay", providers: {
    relay: { name: "Relay", models: ["history-model", "request-model"] },
  } } } as unknown as CliConfig);
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: "omp", providers: { omp: "relay" },
    models: { omp: "request-model" },
    bySession: { [KEY]: { ...EMPTY_SESSION, activeProvider: "relay",
      messages: [{ seq: 1, role: "assistant", text: "reply", ts: null, model: "history-model" }] } } });

  await act(async () => root.render(<ModelProbe />));

  expect(container.querySelector("[data-testid='model']")?.textContent).toBe("history-model|request-model|");
});

it("selects and sends a newly chosen request model after an earlier request", async () => {
  const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
  const onSend = vi.fn();
  vi.mocked(ipc.getCliConfig).mockResolvedValue({ omp: { current: "relay", providers: {
    relay: { name: "Relay", models: ["first-model", "request-model", "new-model"] },
  } } } as unknown as CliConfig);
  vi.mocked(ipc.listEngineModels).mockResolvedValue({ models: [
    { id: "request-model", label: "request-model" }, { id: "new-model", label: "new-model" },
  ], authoritative: true } as never);
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: "omp", providers: { omp: "relay" },
    bySession: { [KEY]: { ...EMPTY_SESSION, activeProvider: "relay", requestedModel: "request-model",
      activeModel: "request-model", messages: [{ seq: 1, role: "assistant", text: "reply", ts: null, model: "history-model" }] } } });
  await act(async () => root.render(<RequestModelPicker onSend={onSend} />));
  const flyout = await openEngineFlyout();
  let modelRow: Element | undefined;
  await vi.waitFor(() => {
    modelRow = [...flyout.querySelectorAll('[role="radio"]')]
      .find((row) => row.textContent?.includes("new-model"));
    expect(modelRow).toBeTruthy();
  });
  await act(async () => (modelRow as HTMLElement).click());
  expect(onSend).toHaveBeenCalledWith("new-model");
  expect(useChatStore.getState().bySession[KEY].requestedModel).toBe("new-model");
  expect([...flyout.querySelectorAll('[role="radio"]')].find((row) => row.textContent?.includes("new-model"))
    ?.getAttribute("aria-checked")).toBe("true");
  expect(container.querySelector("[data-testid='model-state']")?.textContent).toBe("new-model|new-model");
});

it("shows the active tab request in CliMenu and sends that model despite an older requestedModel", async () => {
  const tab = { engine: "omp", sessionId: SID, workspacePath: WS, model: "new-active-model" };
  vi.mocked(ipc.getCliConfig).mockResolvedValue({ omp: { current: "relay", providers: {
    relay: { name: "Relay", models: ["old-requested-model", "new-active-model"] },
  } } } as unknown as CliConfig);
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: "omp", providers: { omp: "relay" },
    bySession: { [KEY]: { ...EMPTY_SESSION, activeProvider: "relay", requestedModel: "old-requested-model" } } });

  await act(async () => root.render(<ModelProbe />));
  const flyout = await openEngineFlyout();
  const selected = [...flyout.querySelectorAll<HTMLElement>('[role="radio"]')]
    .find((row) => row.textContent?.includes("new-active-model"));
  expect(selected?.getAttribute("aria-checked")).toBe("true");
  expect([...flyout.querySelectorAll<HTMLElement>('[role="radio"]')]
    .find((row) => row.textContent?.includes("old-requested-model"))?.getAttribute("aria-checked")).toBe("false");

  await act(async () => {
    await useChatStore.getState().send("hello", []);
  });
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model: "new-active-model" }));
});

it("shows remote workspace choices without desktop channel or model defaults", async () => {
  const tab = { engine: "omp", sessionId: null, workspacePath: WS };
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: "omp",
    workspaces: [{ path: WS, meta: { wsl: {} } }] as never,
    providers: { omp: "desktop-channel" }, models: { omp: "desktop-model" } });
  await act(async () => root.render(<ModelProbe />));
  expect(container.querySelector("[data-testid='model']")?.textContent).toBe("||");
  expect(container.querySelector("[data-testid='model']")?.getAttribute("data-channel")).toBe("");
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

function shownEffort() {
  return container.querySelector("[data-testid='effort']")?.textContent ?? "";
}

describe("the picker follows the session, not a stale tab field", () => {
  it("shows the session's own level when the tab still carries an older one", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS, effort: "max" as const };
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [tab],
      active: tab,
      efforts: ENGINE_DEFAULT,
      bySession: { [KEY]: { ...EMPTY_SESSION, activeEffort: "low" } },
    });

    await act(async () => root.render(<Probe />));

    // The persisted tab field used to win forever, so a level changed in
    // another window never reached this picker.
    expect(shownEffort()).toBe("low");
  });

  it("still honours a starting level chosen on a not-yet-created chat", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, effort: "high" as const };
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [tab],
      active: tab,
      efforts: ENGINE_DEFAULT,
      bySession: {},
    });

    await act(async () => root.render(<Probe />));

    expect(shownEffort()).toBe("high");
  });

  it("falls back to the engine default for a session that never recorded one", async () => {
    const tab = { engine: "omp", sessionId: SID, workspacePath: WS };
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [tab],
      active: tab,
      efforts: ENGINE_DEFAULT,
      bySession: { [KEY]: { ...EMPTY_SESSION } },
    });

    await act(async () => root.render(<Probe />));

    expect(shownEffort()).toBe("medium");
  });
});
