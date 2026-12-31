import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import i18n from "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/sidebar-types";

const repos: AiChatRepo[] = Array.from({ length: 14 }, (_, i) => ({
  id: "roundtrip-" + i,
  label: "Workspace " + (i + 1),
  defaultOpen: i < 8,
  threadLimit: 5,
  threads: Array.from({ length: i === 0 ? 60 : 5 }, (_, j) => ({
    id: `claude/roundtrip-${i}-${j}`,
    label: i === 0 ? `Round-trip session ${j + 1}` : `Session ${i + 1}.${j + 1}`,
    engine: "claude",
    time: "1m",
  })),
}));
const archivedRepos = Array.from({ length: 32 }, (_, i) => ({
  id: "archived-" + i, label: "Archived workspace " + i, threads: [],
}));
const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
async function wait(check: () => boolean, message: string) {
  const until = performance.now() + 3000;
  while (!check()) {
    if (performance.now() > until) throw new Error(message);
    await frame();
  }
}
const button = (name: string) => [...document.querySelectorAll("button")]
  .find((b) => b.textContent?.trim() === name || b.getAttribute("aria-label") === name);

async function checkLists() {
  const scroller = document.querySelector<HTMLElement>("#sidebar-workspaces-panel")!;
  const archived = document.querySelector<HTMLElement>("#sidebar-archived-panel")!;
  const open = document.querySelector<HTMLButtonElement>("#sidebar-open-archive")!;
  const back = document.querySelector<HTMLButtonElement>("#sidebar-back-to-workspaces")!;
  const entryTop = open.getBoundingClientRect().top;
  let archivedOffset = 0;
  const roundTrip = async () => {
    const before = scroller.scrollTop;
    const entry = open.getBoundingClientRect();
    if (entry.top !== entryTop || entry.top < scroller.getBoundingClientRect().bottom - 1) {
      throw new Error("archive moved or overlaps the workspace list");
    }
    open.click();
    await wait(() => document.activeElement === back, "missing archive focus");
    if (archived.scrollTop !== archivedOffset) throw new Error("archive scroll position was lost");
    archived.scrollTop = 240;
    archivedOffset = archived.scrollTop;
    if (!archivedOffset) throw new Error("archive list did not scroll");
    back.click();
    await wait(() => document.activeElement === open, "missing workspace focus");
    await frame();
    if (!button("Round-trip session 40") || Math.abs(scroller.scrollTop - before) > 2) {
      throw new Error(`pagination or scroll was not preserved (${before} -> ${scroller.scrollTop})`);
    }
  };
  await wait(() => !!button(i18n.t("chat.showMoreSessions")), "missing pagination");
  button(i18n.t("chat.showMoreSessions"))!.click();
  await wait(() => !!button("Round-trip session 40"), "page 2 missing");
  button("Round-trip session 40")!.scrollIntoView({ block: "center" });
  await frame();
  if (scroller.scrollTop <= 0) throw new Error("session 40 did not require scrolling");
  await roundTrip();
  scroller.scrollTop = scroller.scrollHeight;
  await roundTrip();

  // Restore a position that still exists after pagination resets.
  scroller.scrollTop = 520;
  const collapse = button(i18n.t("chat.collapseAllWorkspaces"))!;
  collapse.click();
  await wait(() => !button("Round-trip session 40"), "collapsed sessions did not unmount");
  if (scroller.scrollTop >= 520 || open.getBoundingClientRect().top !== entryTop) {
    throw new Error("collapse did not shorten the list or moved the archive entry");
  }
  button(i18n.t("chat.restoreExpandedWorkspaces"))!.click();
  await wait(() => Math.abs(scroller.scrollTop - 520) <= 2, "undo failed to restore the scroll offset");
  if (!button("Round-trip session 5") || button("Round-trip session 6")) throw new Error("undo must show the first page");
  if (scroller.querySelectorAll('button[aria-expanded="true"]').length !== 8) throw new Error("incorrect expansion set");

  if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
    collapse.click();
    await wait(() => !button("Round-trip session 5"), "second collapse failed");
    const shortOffset = scroller.scrollTop;
    button(i18n.t("chat.restoreExpandedWorkspaces"))!.click();
    await frame();
    scroller.dispatchEvent(new WheelEvent("wheel", { bubbles: true, deltaY: -40 }));
    await Promise.allSettled(scroller.getAnimations({ subtree: true })
      .filter((a) => "transitionProperty" in a && a.transitionProperty === "height")
      .map((a) => a.finished));
    await frame();
    if (Math.abs(scroller.scrollTop - shortOffset) > 2) throw new Error("undo overrode user scrolling");
  }
}

function Fixture() {
  const [result, setResult] = useState("Running…");
  useEffect(() => {
    void checkLists().then(() => setResult("PASS"), (error) => setResult(`FAIL: ${error}`));
  }, []);
  return (
    <>
      <pre id="result">{result}</pre>
      <div style={{ position: "fixed", inset: 0, width: 280, height: "100vh", overflow: "hidden" }}>
        <AiChatSidebar flat width={280} repos={repos} archivedRepos={archivedRepos} />
      </div>
    </>
  );
}
localStorage.removeItem("ccgui-next.sidebarExpandedWorkspaces:v1");
createRoot(document.getElementById("root")!).render(<Fixture />);
