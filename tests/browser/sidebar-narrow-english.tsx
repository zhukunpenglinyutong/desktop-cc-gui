import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import "../../src/index.css";
import i18n from "../../src/lib/i18n";

Object.defineProperty(window, "__TAURI_INTERNALS__", {
  value: {
    transformCallback() { return 1; },
    unregisterCallback() {},
    convertFileSrc: (path: string) => path,
    metadata: { currentWebview: { label: "main" }, currentWindow: { label: "main" } },
    async invoke() { return null; },
  },
  configurable: true,
});
const { AiChatSidebar } = await import("../../src/components/application/ai-chat/ai-chat-sidebar");
const query = new URLSearchParams(location.search);
await i18n.changeLanguage(query.get("lang") || "en");
const repos = ["A", "B", "C"].map((id, index) => ({
  id, label: id, defaultOpen: index === 0,
  threads: [{ id: id + "/session", label: id, engine: index ? "claude" : "codex", time: "1m" }],
}));
const archivedRepos = Array.from({ length: query.has("many") ? 123 : 0 }, (_, i) => ({
  id: "old-" + i, label: "Old " + i, threads: [],
}));
localStorage.removeItem("ccgui-next.sidebarExpandedWorkspaces:v1");
let clicks = 0;
flushSync(() => createRoot(document.getElementById("root")!).render(
  <>
    <pre id="result" style={{ position: "fixed", left: 320 }}>Running…</pre>
    <div id="host" style={{ width: 200, height: "100vh" }}>
      <AiChatSidebar flat width={200} repos={repos} archivedRepos={archivedRepos}
        onAddWorkspace={() => { clicks++; }} />
    </div>
  </>,
));

const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
async function check() {
  await frame();
  await document.fonts.ready;
  const host = document.getElementById("host")!;
  const bounds = host.getBoundingClientRect();
  const heading = host.querySelector<HTMLElement>("#sidebar-workspaces-heading")!;
  const controls = [...heading.parentElement!.querySelectorAll("button")];
  const add = controls.filter((b) => b.ariaLabel === i18n.t("chat.addWorkspace"));
  const filter = controls.find((b) => b.ariaLabel === i18n.t("chat.engineFilter"));
  const collapse = controls.find((b) => b.ariaLabel === i18n.t("chat.collapseAllWorkspaces"));
  const archive = host.querySelector<HTMLButtonElement>("#sidebar-open-archive")!;
  const back = host.querySelector<HTMLButtonElement>("#sidebar-back-to-workspaces")!;
  if (add.length !== 1 || !filter || !collapse) throw new Error("missing or duplicate header control");
  if (archive.ariaLabel !== i18n.t("chat.archivedWorkspaces", { count: archivedRepos.length })) throw new Error("incorrect archive count");
  const title = heading.getBoundingClientRect();
  if (title.left < bounds.left || title.right > collapse.getBoundingClientRect().left ||
      heading.scrollWidth > heading.clientWidth || title.bottom <= collapse.getBoundingClientRect().top) {
    throw new Error("title clipped, wrapped or overlapping");
  }
  function checkButton(button: HTMLButtonElement) {
    const r = button.getBoundingClientRect();
    if (r.left < bounds.left || r.right > bounds.right || button.scrollWidth > button.clientWidth) {
      throw new Error("clipped control " + (button.ariaLabel || button.innerText));
    }
    for (const x of [r.left + 2, r.left + r.width / 2, r.right - 2]) {
      if (document.elementFromPoint(x, r.top + r.height / 2)?.closest("button") !== button) {
        throw new Error("overlapping control " + (button.ariaLabel || button.innerText));
      }
    }
  }
  [archive, collapse, filter, add[0]].forEach(checkButton);
  collapse.click();
  await frame();
  if (collapse.ariaLabel !== i18n.t("chat.restoreExpandedWorkspaces")) throw new Error("missing restore");
  checkButton(collapse);
  archive.click();
  await frame();
  checkButton(back);
  if (document.activeElement !== back || !archive.closest("[inert]")) throw new Error("archive not selected");
  back.click();
  await frame();
  if (document.activeElement !== archive || collapse.disabled) throw new Error("workspace focus or undo lost");
  collapse.click();
  await frame();
  if (collapse.ariaLabel !== i18n.t("chat.collapseAllWorkspaces")) throw new Error("restore failed");
  add[0].click();
  if (clicks !== 1) throw new Error("add failed");
  filter.click();
  await frame();
  if (!document.querySelector('[role="dialog"]')) throw new Error("filter did not open");
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
}

void check().then(
  () => { document.getElementById("result")!.textContent = "PASS"; },
  (error) => { document.getElementById("result")!.textContent = "FAIL: " + error; },
);
