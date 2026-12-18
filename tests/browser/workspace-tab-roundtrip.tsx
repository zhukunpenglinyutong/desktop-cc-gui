import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/sidebar-types";

const repos: AiChatRepo[] = [{ id: "roundtrip", label: "Round-trip workspace", defaultOpen: true, threadLimit: 5, threads: Array.from({ length: 60 }, (_, i) => ({ id: `claude/roundtrip-${i}`, label: `Round-trip session ${i + 1}`, engine: "claude", time: "1m" })) }];
const archivedRepos: AiChatRepo[] = [{ id: "archived", label: "Archived workspace", threads: [] }];
function Fixture() {
  const [result, setResult] = useState("Running…");
  useEffect(() => {
    const wait = async (fn: () => boolean) => { const until = performance.now() + 3000; while (!fn()) { if (performance.now() > until) throw new Error("timeout"); await new Promise<void>((resolve) => requestAnimationFrame(() => resolve())); } };
    void (async () => { try {
      const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.trim() === name || b.getAttribute("aria-label") === name);
      await wait(() => Boolean(button("加载更多"))); button("加载更多")!.click(); await wait(() => Boolean(button("Round-trip session 40")));
      const scroller = document.querySelector<HTMLElement>("#sidebar-workspaces-panel"); if (!scroller) throw new Error("sidebar scroller missing");
      await wait(() => scroller.scrollHeight > scroller.clientHeight + 200);
      const item = button("Round-trip session 40")!; item.scrollIntoView({ block: "center" }); await new Promise<void>((resolve) => requestAnimationFrame(() => resolve())); const before = scroller.scrollTop; if (before <= 0) throw new Error("item 40 did not require scrolling"); scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
      button("已归档 (1)")!.click(); await wait(() => document.querySelector("#sidebar-archived-tab")?.getAttribute("aria-selected") === "true"); await new Promise<void>((resolve) => requestAnimationFrame(() => resolve())); button("工作区")!.click(); await wait(() => document.querySelector("#sidebar-workspaces-tab")?.getAttribute("aria-selected") === "true"); await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
      if (!button("Round-trip session 40") || Math.abs(scroller.scrollTop - before) > 2) throw new Error(`pagination or scroll was not preserved (${before} -> ${scroller.scrollTop})`); setResult("PASS");
    } catch (error) { setResult(`FAIL: ${String(error)}`); } })();
  }, []);
  return <><pre id="result">{result}</pre><div style={{ position: "fixed", inset: 0, width: 280, height: "100vh", overflow: "hidden" }}><AiChatSidebar flat width={280} repos={repos} archivedRepos={archivedRepos} /></div></>;
}
createRoot(document.getElementById("root")!).render(<Fixture />);
