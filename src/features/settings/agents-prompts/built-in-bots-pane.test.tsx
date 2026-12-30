import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { BuiltInBotsPane } from "./built-in-bots-pane";

const ipc = vi.hoisted(() => ({
  listBuiltInAgents: vi.fn(),
  getBuiltInAgentPrompt: vi.fn(),
  setBuiltInAgentDivisionEnabled: vi.fn(),
}));
const store = vi.hoisted(() => ({ create: vi.fn(), refresh: vi.fn() }));
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/features/bots/bot-store", () => ({
  currentCatalogLocale: () => i18n.language,
  useBotStore: { getState: () => store },
}));

const agent = { id: "fixture", divisionId: "dept", name: "Agent", description: "Intro", enabled: false };
function catalog(name: string, enabled = false) {
  return {
    provider: { displayName: "Provider", sourceRevision: "r", license: "MIT" },
    divisions: [{ id: "dept", count: 1, enabledCount: Number(enabled), label: "Division" }],
    agents: [{ ...agent, name, enabled }],
  };
}

let root: Root;
let container: HTMLDivElement;
const copied = vi.fn();
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.resetAllMocks();
  ipc.listBuiltInAgents.mockResolvedValue(catalog("Agent"));
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function show() {
  await act(async () => root.render(<BuiltInBotsPane onCopied={copied} />));
}

function icon(key: string) {
  return container.querySelector<HTMLButtonElement>('button[aria-label="' + i18n.t(key) + '"]')!;
}

it("does not revive a closed prompt preview when its request resolves", async () => {
  const pending = Promise.withResolvers<{ prompt: string }>();
  ipc.getBuiltInAgentPrompt.mockReturnValueOnce(pending.promise);
  await show();
  await act(async () => icon("settings.agentBuiltInViewPrompt").click());
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog).toBeTruthy();
  await act(async () => {
    dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  });
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  await act(async () => pending.resolve({ prompt: "late" }));
  expect(document.querySelector('[role="dialog"]')).toBeNull();
});

it("copies name, description and prompt into one custom bot", async () => {
  const bot = { id: "new" };
  ipc.getBuiltInAgentPrompt.mockResolvedValueOnce({ prompt: "Persona" });
  store.create.mockResolvedValueOnce(bot);
  await show();
  await act(async () => icon("settings.agentBuiltInCopy").click());
  expect(store.create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    name: "Agent", description: "Intro", soul: "Persona", builtinId: "fixture", source: "builtin",
  }));
  expect(copied).toHaveBeenCalledExactlyOnceWith(bot);
});

it("discards a late catalog for an earlier language", async () => {
  const pending = Promise.withResolvers<ReturnType<typeof catalog>>();
  ipc.listBuiltInAgents.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(catalog("latest"));
  const language = i18n.language;
  try {
    await show();
    await act(async () => { await i18n.changeLanguage(language === "en" ? "zh" : "en"); });
    expect(container.textContent).toContain("latest");
    await act(async () => pending.resolve(catalog("obsolete")));
    expect(container.textContent).toContain("latest");
    expect(container.textContent).not.toContain("obsolete");
  } finally {
    await act(async () => { await i18n.changeLanguage(language); });
  }
});
