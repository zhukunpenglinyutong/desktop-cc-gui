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
  providerFilePaths: vi.fn(async () => ["fixture.toml", "fixture.json"]),
  officialConfigRead: vi.fn(),
  officialConfigWrite: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc }));
const platform = vi.hoisted(() => ({ pickFile: vi.fn(), isWeb: false }));
vi.mock("@/lib/platform", () => platform);

let root: Root;
function Probe({ engine, enabled = true }: { engine: EngineId; enabled?: boolean }) {
  const cli = useCliConfig(engine);
  return <CliOfficialEditDialog cli={{ ...cli, enabled, officialEditing: true }} />;
}
async function render(engine: EngineId) {
  await act(async () => root.render(<Probe engine={engine} />));
  await act(async () => button("settings.cliOfficialReadAllow").click());
}
function change(path: string, value: string) {
  const input = document.querySelector<HTMLTextAreaElement>(`[aria-label="${path}"]`)!;
  const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!;
  act(() => {
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
function button(key: string) {
  return [...document.querySelectorAll("button")].find((item) => item.textContent === i18n.t(key))!;
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.clearAllMocks();
  platform.isWeb = false;
  root = createRoot(document.createElement("div"));
});
afterEach(async () => { await act(async () => root.unmount()); });

it("uses an empty object only for missing JSON files and preserves the TOML file as empty", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "", exists: false, version: "absent" },
    { path: "fixture.json", format: "json", content: "", exists: false, version: "absent" },
  ]);
  await render("codex");
  expect(document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.toml"]')?.value).toBe("");
  expect(JSON.parse(document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.json"]')!.value)).toEqual({});
  await act(async () => button("common.confirm").click());
  // Neither placeholder is an edit. Creating a login here would overwrite a
  // login established by the CLI between opening and saving.
  expect(ipc.officialConfigWrite).not.toHaveBeenCalled();
});

it("keeps invalid JSON after a late read from a different engine", async () => {
  const pending = Promise.withResolvers<unknown>();
  ipc.officialConfigRead.mockReturnValueOnce(pending.promise).mockResolvedValueOnce([
    { path: "fixture.json", format: "json", content: "{draft", exists: true, version: "v1" },
  ]);
  await render("codex");
  await render("claude");
  await act(async () => {
    pending.resolve([{ path: "other.json", format: "json", content: "{}", exists: true, version: "v1" }]);
  });
  await act(async () => button("settings.cliFormatJson").click());
  expect(document.querySelector("textarea")?.value).toBe("{draft");
  expect(button("common.confirm").disabled).toBe(true);
  expect(ipc.officialConfigWrite).not.toHaveBeenCalled();
});

it("keeps an unchanged authentication file out of model configuration saves", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "model = 'a'", exists: true, version: "v1" },
    { path: "fixture.json", format: "json", content: '{"state":"fixture"}', exists: true, version: "v1" },
  ]);
  await render("codex");
  change("fixture.toml", "model = 'b'");
  await act(async () => button("common.confirm").click());
  expect(ipc.officialConfigWrite).toHaveBeenCalledExactlyOnceWith("codex", [
    { path: "fixture.toml", content: "model = 'b'", version: "v1" },
  ], ["fixture.toml", "fixture.json"]);
});

it("leave a login created after opening the editor untouched", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "model = 'a'", exists: true, version: "v1" },
    { path: "fixture.json", format: "json", content: "", exists: false, version: "absent" },
  ]);
  await render("codex");
  const fakeDisk = new Map([["fixture.json", '{"state":"fresh login"}']]);
  ipc.officialConfigWrite.mockImplementationOnce(async (_engine, files) => {
    for (const file of files) fakeDisk.set(file.path, file.content);
  });
  change("fixture.toml", "model = 'b'");
  await act(async () => button("common.confirm").click());
  expect(fakeDisk.get("fixture.toml")).toEqual("model = 'b'");
  expect(fakeDisk.get("fixture.json")).toEqual('{"state":"fresh login"}');
});

it("shows the actual paths and reads nothing if consent is cancelled", async () => {
  await act(async () => root.render(<Probe engine="codex" />));
  expect(document.body.textContent).toContain("fixture.toml");
  expect(document.body.textContent).toContain("fixture.json");
  await act(async () => button("common.cancel").click());
  expect(ipc.officialConfigRead).not.toHaveBeenCalled();
  expect(ipc.officialConfigWrite).not.toHaveBeenCalled();
});

it("never requests file access from Web or while the engine is disabled", async () => {
  await act(async () => root.render(<Probe engine="codex" enabled={false} />));
  platform.isWeb = true;
  await act(async () => root.render(<Probe engine="codex" />));
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(ipc.providerFilePaths).not.toHaveBeenCalled();
  expect(ipc.officialConfigRead).not.toHaveBeenCalled();
});

it("submits edits for missing files with their original version, retaining drafts on conflict", async () => {
  ipc.officialConfigRead.mockResolvedValueOnce([
    { path: "fixture.toml", format: "toml", content: "", exists: false, version: "absent" },
    { path: "fixture.json", format: "json", content: "", exists: false, version: "absent" },
  ]);
  await render("codex");
  const paths = ["fixture.toml", "fixture.json"];
  expect(ipc.officialConfigRead).toHaveBeenCalledExactlyOnceWith("codex", paths);
  change("fixture.toml", "x = 1");
  change("fixture.json", '{"x":1}');
  ipc.officialConfigWrite.mockRejectedValueOnce("CCGUI_OFFICIAL_CONFIG_CHANGED");
  await act(async () => button("common.confirm").click());
  expect(ipc.officialConfigWrite).toHaveBeenCalledExactlyOnceWith("codex", [
    { path: "fixture.toml", content: "x = 1", version: "absent" },
    { path: "fixture.json", content: '{"x":1}', version: "absent" },
  ], paths);
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("settings.cliOfficialChanged"));
  expect(document.querySelector<HTMLTextAreaElement>('[aria-label="fixture.json"]')?.value).toBe('{"x":1}');
});
