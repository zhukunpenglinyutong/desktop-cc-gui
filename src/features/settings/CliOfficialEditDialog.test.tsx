import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { CliOfficialEditDialog } from "./CliOfficialEditDialog";
import { useCliConfig } from "./useCliConfig";
import type { EngineId } from "./providers";

const ipc = vi.hoisted(() => ({
  getCliConfig: vi.fn(async () => ({})),
  checkCcSwitch: vi.fn(async () => ({ installed: false })),
  officialConfigRead: vi.fn(),
  officialConfigWrite: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/lib/platform", () => ({ pickFile: vi.fn() }));

let root: Root;
function Probe({ engine }: { engine: EngineId }) {
  const cli = useCliConfig(engine);
  return <CliOfficialEditDialog cli={{ ...cli, officialEditing: true }} />;
}
async function render(engine: EngineId) {
  await act(async () => root.render(<Probe engine={engine} />));
}
function button(key: string) {
  return [...document.querySelectorAll("button")].find((item) => item.textContent === i18n.t(key))!;
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.clearAllMocks();
  root = createRoot(document.createElement("div"));
});
afterEach(async () => { await act(async () => root.unmount()); });

it("uses an empty object only for missing JSON files and preserves the TOML file as empty", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "", exists: false },
    { path: "fixture.json", format: "json", content: "", exists: false },
  ]);
  await render("codex");
  expect(document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.toml"]')?.value).toBe("");
  expect(JSON.parse(document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.json"]')!.value)).toEqual({});
  await act(async () => button("common.confirm").click());
  expect(ipc.officialConfigWrite).toHaveBeenCalledExactlyOnceWith("codex", [
    { path: "fixture.toml", content: "" },
    { path: "fixture.json", content: "{\n}\n" },
  ]);
});

it("keeps invalid JSON after a late read from a different engine", async () => {
  const pending = Promise.withResolvers<unknown>();
  ipc.officialConfigRead.mockReturnValueOnce(pending.promise).mockResolvedValueOnce([
    { path: "fixture.json", format: "json", content: "{draft", exists: true },
  ]);
  await render("codex");
  await render("claude");
  await act(async () => {
    pending.resolve([{ path: "other.json", format: "json", content: "{}", exists: true }]);
  });
  await act(async () => button("settings.cliFormatJson").click());
  expect(document.querySelector("textarea")?.value).toBe("{draft");
  expect(button("common.confirm").disabled).toBe(true);
  expect(ipc.officialConfigWrite).not.toHaveBeenCalled();
});

it("keeps an unchanged authentication file out of model configuration saves", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "model = 'a'", exists: true },
    { path: "fixture.json", format: "json", content: '{"state":"fixture"}', exists: true },
  ]);
  await render("codex");
  const input = document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.toml"]')!;
  const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!;
  act(() => {
    setter.call(input, "model = 'b'");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => button("common.confirm").click());
  expect(ipc.officialConfigWrite).toHaveBeenCalledExactlyOnceWith("codex", [
    { path: "fixture.toml", content: "model = 'b'" },
  ]);
});
