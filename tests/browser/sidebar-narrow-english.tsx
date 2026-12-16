import { createRoot } from "react-dom/client";
import "../../src/index.css";
import i18n from "../../src/lib/i18n";
Object.defineProperty(window, "__TAURI_INTERNALS__", { value: { transformCallback() { return 1; }, unregisterCallback() {}, convertFileSrc: (path: string) => path, metadata: { currentWebview: { label: "main" }, currentWindow: { label: "main" } }, async invoke() { return null; } }, configurable: true });
const { AiChatSidebar } = await import("../../src/components/application/ai-chat/ai-chat-sidebar");
await i18n.changeLanguage("en");
const repos = [{ id: "narrow", label: "Narrow workspace", defaultOpen: true, threads: [{ id: "claude/a", label: "A", engine: "claude", time: "1m" }, { id: "codex/b", label: "B", engine: "codex", time: "1m" }] }];
let clicks = 0;
function Fixture() { return <><pre id="result">Running…</pre><div id="host" style={{ width: 200, height: "100vh" }}><AiChatSidebar flat width={200} repos={repos} onAddWorkspace={() => { clicks++; }} /></div></>; }
createRoot(document.getElementById("root")!).render(<Fixture />);
setTimeout(() => { const host = document.getElementById("host")!; const buttons = [...host.querySelectorAll<HTMLElement>("button")]; const add = buttons.filter((b) => b.getAttribute("aria-label") === "Add workspace"); const filter = buttons.find((b) => b.getAttribute("aria-label") === "Filter sessions by engine"); const r = host.getBoundingClientRect(); const visible = (b?: HTMLElement) => Boolean(b && b.getBoundingClientRect().right <= r.right + 1 && b.getBoundingClientRect().left >= r.left - 1); const errors: string[] = []; if (add.length !== 1) errors.push("duplicate add workspace button"); if (!filter) errors.push("engine filter missing"); if (!visible(add[0]) || !visible(filter)) errors.push("header controls clipped"); if (filter && visible(filter)) filter.click(); if (visible(add[0])) add[0].click(); document.getElementById("result")!.textContent = errors.length ? `FAIL: ${errors.join(", ")}` : `PASS: ${clicks === 1 ? "controls clickable" : "click failed"}`; }, 500);
