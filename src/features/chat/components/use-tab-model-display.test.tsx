import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { useChatStore, sessionKey } from "../store";
import { EMPTY_SESSION } from "../store/stream";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import { useTabModelDisplay } from "./use-tab-model-display";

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
  localStorage.clear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function shownEffort() {
  return container.querySelector("[data-testid='effort']")?.textContent ?? "";
}

function SelectionProbe({
  models,
  providers,
}: {
  models: Record<string, string>;
  providers: Record<string, string>;
}) {
  const active = useChatStore((s) => s.active);
  const activeEngine = useChatStore((s) => s.activeEngine);
  const key = active
    ? sessionKey(active.engine, active.sessionId, active.workspacePath)
    : "";
  const { displayModels, displayProviders } = useTabModelDisplay({
    active,
    activeEngine,
    sessionKey: key,
    models,
    efforts: {},
    providers,
  });
  return (
    <>
      <span data-testid="provider">{displayProviders[activeEngine] ?? ""}</span>
      <span data-testid="model">{displayModels[activeEngine] ?? ""}</span>
    </>
  );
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

  it("keeps the menu's channel checkbox on a pending tab's explicit official source", async () => {
    const tab = {
      engine: "codex",
      sessionId: null,
      workspacePath: WS,
      model: "gpt-5",
      provider: PSEUDO_LOCAL,
    };
    useChatStore.setState({
      activeEngine: "codex",
      openTabs: [tab],
      active: tab,
      bySession: {},
    });

    await act(async () =>
      root.render(
        <SelectionProbe
          models={{ codex: "chan-b\u001fflash" }}
          providers={{ codex: "chan-b" }}
        />,
      ),
    );

    expect(container.querySelector("[data-testid='provider']")?.textContent).toBe(
      PSEUDO_LOCAL,
    );
    expect(container.querySelector("[data-testid='model']")?.textContent).toBe(
      "gpt-5",
    );
  });
});
