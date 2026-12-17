// Real CLI settings card with fixture-only IPC; never reads or writes user settings.
import { useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import i18n from "../../src/lib/i18n";
import { ipc, type AppSettings } from "../../src/lib/ipc";
import { CliEngineSettingsCard } from "../../src/features/settings/CliEngineSettingsCard";
import { WorkspaceContextMenu } from "../../src/components/application/ai-chat/workspace-context-menu";
import { useChatStore } from "../../src/features/chat/store";
import type { CliConfigState } from "../../src/features/settings/useCliConfig";

const STORAGE_KEY = "fixture.workspaceExtensions";
let saved = JSON.parse(sessionStorage.getItem(STORAGE_KEY) ?? '{"customModels":{}}') as AppSettings;
let failSave = false;
let pending: PromiseWithResolvers<void> | null = null;
ipc.getAppSettings = async () => ({ ...saved });
ipc.updateAppSettings = async (next) => {
  saved = next;
  sessionStorage.setItem(STORAGE_KEY, JSON.stringify(saved));
};
const workspace = { id: "sample", path: "/projects/sample", name: "sample", lastOpenedAt: null, sortOrder: 0, groupId: null };
useChatStore.setState({ workspaces: [workspace], engines: [], workspaceDefaultEngines: {} });
async function saveChoice(key: string, value: boolean) {
  if (failSave) throw new Error("Fixture: settings are read-only");
  if (pending) await pending.promise;
  sessionStorage.setItem(key, String(value));
  window.dispatchEvent(new Event("fixture-settings-saved"));
  return value;
}
ipc.getOmpWorkspaceExtensions = async () => sessionStorage.getItem("fixture.omp") === "true";
ipc.setOmpWorkspaceExtensions = (enabled) => saveChoice("fixture.omp", enabled);
ipc.preparePiWorkspaceTrust = async (_id, root) => ({ root, directoryId: "test" });
ipc.getPiWorkspaceTrust = async () => sessionStorage.getItem("fixture.pi") === "true";
ipc.setPiWorkspaceTrust = (_id, _path, trusted) => saveChoice("fixture.pi", trusted);

function Fixture() {
  const [engine, setEngine] = useState<"pi" | "omp" | "claude">("pi");
  const [enabled, setEnabled] = useState(true);
  const [failing, setFailing] = useState(false);
  const [delayed, setDelayed] = useState(false);
  const [generation, setGeneration] = useState(0);
  const [menu, setMenu] = useState(false);
  const cli = {
    t: i18n.t, engine, enabled, busy: false, officialActive: true,
    activate: () => {},
  } as CliConfigState;
  return (
    <main className="min-h-screen bg-background-primary-default p-6 text-text-primary">
      <h1>工作区 .pi 扩展设置：真实组件 / 隔离 IPC</h1>
      <div className="my-4 flex flex-wrap gap-4">
        {(["pi", "omp", "claude"] as const).map((id) => (
          <button key={id} id={`engine-${id}`} onClick={() => setEngine(id)}>{id}</button>
        ))}
        <button id="workspace-menu" onClick={() => setMenu(true)}>工作区菜单</button>
        <button id="disable-cli" onClick={() => setEnabled(!enabled)}>引擎：{enabled ? "启用" : "停用"}</button>
        <button id="fail-save" onClick={() => { failSave = !failing; setFailing(!failing); }}>保存失败：{failing ? "开" : "关"}</button>
        <button id="delay-save" onClick={() => {
          if (pending) { pending.resolve(); pending = null; }
          else pending = Promise.withResolvers<void>();
          setDelayed(!delayed);
        }}>{delayed ? "完成保存" : "延迟保存"}</button>
        <button id="remount" onClick={() => setGeneration(generation + 1)}>重新打开设置</button>
        <button id="reset-settings" onClick={() => {
          saved = { customModels: {} } as AppSettings;
          sessionStorage.removeItem(STORAGE_KEY);
          sessionStorage.removeItem("fixture.pi");
          sessionStorage.removeItem("fixture.omp");
          setGeneration(generation + 1);
        }}>重置夹具</button>
      </div>
      {menu && <WorkspaceContextMenu menu={{ x: 150, y: 120, workspaceId: workspace.id, archived: false }} onClose={() => setMenu(false)} />}
      <div className="max-w-3xl">
        <CliEngineSettingsCard key={generation} cli={cli} onEditOfficial={() => {}} />
      </div>
    </main>
  );
}

void i18n.changeLanguage("zh").then(() => {
  createRoot(document.getElementById("fixture")!).render(<Fixture />);
});
