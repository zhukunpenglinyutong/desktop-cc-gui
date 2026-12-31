// Open /tests/browser/workspace-drag.html with the Vite dev server running.
// Exercises the real sidebar drag with synthetic pointer gestures: dropping
// a workspace row onto another group's container calls
// onDropWorkspaceToSection (group id / 已归档 sentinel / null = ungrouped),
// single-member sections stay draggable, the fixed archive entry is the
// archive target, empty groups stay visible, and a plain in-section drag
// still commits a reorder. No app, no
// backend, no saved state.
import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo, AiChatRepoSection } from "../../src/components/application/ai-chat/ai-chat-sidebar";

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

const repos: AiChatRepo[] = [
  { id: "ws-1", label: "ungrouped-one", threads: [] },
  { id: "ws-2", label: "alpha-app", threads: [] },
  { id: "ws-3", label: "beta-one", threads: [] },
  { id: "ws-4", label: "beta-two", threads: [] },
];
const sections: AiChatRepoSection[] = [
  { id: null, name: "", repos: [repos[0]] },
  { id: "g1", name: "Alpha", repos: [repos[1]] },
  { id: "g2", name: "Beta", repos: [repos[2], repos[3]] },
  { id: "g3", name: "Empty", repos: [] },
];
const allGroupedSections = sections.filter((section) => section.id !== null && section.repos.length > 0);
const archivedRepos: AiChatRepo[] = [{ id: "ws-9", label: "old-project", threads: [] }];
const groupedStorageKey = "fixture:header-drop";
function GroupedFixture({ onDrop }: { onDrop: (id: string, target: string | null) => void }) {
  const [groups, setGroups] = useState<AiChatRepoSection[]>(() => {
    const saved = localStorage.getItem(groupedStorageKey);
    return saved ? JSON.parse(saved) : allGroupedSections;
  });
  return <AiChatSidebar flat repos={repos} sections={groups} onDropWorkspaceToSection={(id, target) => {
    onDrop(id, target);
    const next = groups.map((section) => ({ ...section, repos: section.repos.filter((repo) => repo.id !== id) }));
    let destination = next.find((section) => section.id === target);
    if (!destination) { destination = { id: target, name: "", repos: [] }; next.unshift(destination); }
    destination.repos.push(repos.find((repo) => repo.id === id)!);
    localStorage.setItem(groupedStorageKey, JSON.stringify(next));
    setGroups(next);
  }} />;
}

type DropCall = { id: string; target: string | null };

function center(el: Element): { x: number; y: number } {
  const r = el.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}

function pointer(
  type: "pointerdown" | "pointermove" | "pointerup" | "pointercancel",
  x: number,
  y: number,
): PointerEvent {
  return new PointerEvent(type, {
    bubbles: true,
    cancelable: true,
    pointerId: 7,
    isPrimary: true,
    button: 0,
    buttons: type === "pointerup" || type === "pointercancel" ? 0 : 1,
    clientX: x,
    clientY: y,
  });
}

/** Resolve the target after lifting the grip and starting the preview. */
async function dragRowTo(
  workspaceId: string,
  target: [number, number] | (() => [number, number]),
  scope: ParentNode = document,
): Promise<void> {
  const row = scope.querySelector(`[data-workspace-id="${workspaceId}"]`);
  const grip = row?.querySelector("button");
  if (!row || !grip) throw new Error(`row or grip missing for ${workspaceId}`);
  const from = center(grip);
  grip.dispatchEvent(pointer("pointerdown", from.x, from.y));
  await sleep(50);
  window.dispatchEvent(pointer("pointermove", from.x, from.y + 8));
  await sleep(150);
  const [x, y] = typeof target === "function" ? target() : target;
  const steps = 12;
  for (let i = 1; i <= steps; i++) {
    window.dispatchEvent(
      pointer(
        "pointermove",
        from.x + ((x - from.x) * i) / steps,
        from.y + 8 + ((y - from.y - 8) * i) / steps,
      ),
    );
    await sleep(16);
  }
  window.dispatchEvent(pointer("pointerup", x, y));
  // motion's onDragEnd lands post-render; the no-drag fallback takes 120ms.
  await sleep(300);
}

/** Center of a section's drop container (group / ungrouped / 已归档). */
function sectionCenter(attrValue: string): [number, number] {
  const el = document.querySelector(`[data-workspace-drop-target="${attrValue}"]`);
  if (!el) throw new Error(`drop target missing: "${attrValue}"`);
  const { x, y } = center(el);
  return [x, y];
}

function Test() {
  const drops = useRef<DropCall[]>([]);
  const reorders = useRef<string[][]>([]);
  const [result, setResult] = useState("Running…");

  useEffect(() => {
    let cancelled = false;
    async function run() {
      const failures: string[] = [];
      await sleep(400);
      try {
        // 1. Ungrouped row → group g2's container: a move, not a reorder.
        await dragRowTo("ws-1", () => sectionCenter("g2"));
        // The moved row left the tree (fixture keeps props static, so the
        // sidebar re-renders from the same sections — only callbacks count).
        if (!drops.current.some((d) => d.id === "ws-1" && d.target === "g2")) {
          failures.push(`drop onto group g2 not reported: ${JSON.stringify(drops.current)}`);
        }
        if (reorders.current.length !== 0) {
          failures.push(`group drop also committed a reorder: ${JSON.stringify(reorders.current)}`);
        }

        // 2. Single-member group g1 → fixed archive entry.
        const archiveEntry = document.querySelector('#sidebar-open-archive');
        if (!archiveEntry || archiveEntry.getAttribute("data-workspace-drop-target") !== "__archived__") throw new Error("Archive entry missing");

        const groupedHost = document.createElement("div");
        groupedHost.style.cssText = "position:fixed;top:0;right:280px;width:260px;height:100vh";
        document.body.append(groupedHost);
        localStorage.removeItem(groupedStorageKey);
        let groupedRoot = createRoot(groupedHost);
        const renderGrouped = () => groupedRoot.render(<GroupedFixture onDrop={(id, target) => drops.current.push({ id, target })} />);
        renderGrouped();
        await sleep(100);
        const workspaceHeader = groupedHost.querySelector<HTMLElement>('#sidebar-workspaces-heading');
        if (!workspaceHeader || !workspaceHeader.getClientRects().length) {
          failures.push("visible 工作区 header missing in all-grouped state");
        } else {
          await dragRowTo("ws-2", () => {
            const rect = workspaceHeader.getBoundingClientRect();
            return [rect.left + rect.width / 2, rect.top + rect.height / 2];
          }, groupedHost);
          if (!drops.current.some((d) => d.id === "ws-2" && d.target === null)) {
            failures.push(`drop onto visible 工作区 header not reported: ${JSON.stringify(drops.current)}`);
          }
        }
        groupedRoot.unmount();
        groupedRoot = createRoot(groupedHost);
        renderGrouped();
        await sleep(100);
        const restored = groupedHost.querySelector('[data-workspace-id="ws-2"]');
        if (restored?.closest('[data-workspace-drop-target]')?.getAttribute("data-workspace-drop-target") !== "") {
          failures.push("header drop did not persist ungrouped membership after remount");
        }
        groupedRoot.unmount();
        groupedHost.remove();
        localStorage.removeItem(groupedStorageKey);

        const archivePoint = center(archiveEntry);
        await dragRowTo("ws-2", [archivePoint.x, archivePoint.y]);
        if (!drops.current.some((d) => d.id === "ws-2" && d.target === "__archived__")) {
          failures.push(`drop onto 已归档 not reported: ${JSON.stringify(drops.current)}`);
        }
        if (drops.current.filter((d) => d.id === "ws-2" && d.target === "__archived__").length !== 1) failures.push("archive drop fired more than once");

        // Drag across a sibling so a reorder preview exists before release.
        const panel = document.querySelector<HTMLElement>("#sidebar-workspaces-panel")!;
        panel.scrollTop = panel.scrollHeight;
        const bounds = panel.getBoundingClientRect();
        const blank: [number, number] = [bounds.left + bounds.width / 2, bounds.bottom - 12];
        if (document.elementFromPoint(...blank) !== panel) throw new Error("expected blank panel padding");
        const beforeBlank = drops.current.length;
        await dragRowTo("ws-3", blank);
        if (drops.current.length !== beforeBlank || reorders.current.length) failures.push("blank-area drag changed workspace state");
        const cancelGrip = document.querySelector('[data-workspace-id="ws-3"]')?.querySelector("button");
        if (!cancelGrip) throw new Error("cancel grip missing");
        const cancelPoint = center(cancelGrip);
        cancelGrip.dispatchEvent(pointer("pointerdown", cancelPoint.x, cancelPoint.y));
        await sleep(40);
        window.dispatchEvent(pointer("pointermove", cancelPoint.x, cancelPoint.y + 48));
        await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
        window.dispatchEvent(pointer("pointercancel", cancelPoint.x, cancelPoint.y + 48));
        await sleep(200);
        if (drops.current.length !== beforeBlank || reorders.current.length) failures.push("cancelled drag changed workspace state");
        panel.scrollTop = 0;

        const emptyHost = document.createElement("div");
        emptyHost.style.cssText = "position:fixed;top:0;left:0;width:200px;height:100vh";
        document.body.append(emptyHost);
        const emptyRoot = createRoot(emptyHost);
        const emptyDrops: DropCall[] = [];
        emptyRoot.render(<AiChatSidebar flat width={200} repos={repos} archivedRepos={[]}
          onReorderWorkspaces={(ids) => reorders.current.push(ids)}
          onDropWorkspaceToSection={(id, target) => emptyDrops.push({ id, target })} />);
        await sleep(100);
        const emptyArchive = center(emptyHost.querySelector("#sidebar-open-archive")!);
        await dragRowTo("ws-4", [emptyArchive.x, emptyArchive.y], emptyHost);
        if (emptyDrops.length !== 1 || emptyDrops[0].id !== "ws-4" || emptyDrops[0].target !== "__archived__" || reorders.current.length) {
          failures.push(`empty archive drop: ${JSON.stringify(emptyDrops)}; reorders: ${JSON.stringify(reorders.current)}`);
        }
        emptyRoot.unmount();
        emptyHost.remove();

        // 3. Group g2 row → ungrouped container: target null.
        await dragRowTo("ws-3", () => sectionCenter(""));
        if (!drops.current.some((d) => d.id === "ws-3" && d.target === null)) {
          failures.push(`drop onto ungrouped not reported: ${JSON.stringify(drops.current)}`);
        }

        // 4. Empty groups must remain visible and accept a drop.
        if (!document.querySelector('[data-workspace-drop-target="g3"]')) failures.push("empty group g3 not visible at rest");
        const row4 = document.querySelector('[data-workspace-id="ws-4"]');
        const grip4 = row4?.querySelector("button");
        if (!row4 || !grip4) throw new Error("ws-4 row or grip missing");
        const from4 = center(grip4);
        grip4.dispatchEvent(pointer("pointerdown", from4.x, from4.y));
        await sleep(50);
        window.dispatchEvent(pointer("pointermove", from4.x, from4.y + 8));
        await sleep(150);
        const g3 = document.querySelector('[data-workspace-drop-target="g3"]');
        if (!g3) {
          failures.push("empty group g3 did not mount mid-drag");
          window.dispatchEvent(pointer("pointerup", from4.x, from4.y + 8));
          await sleep(300);
        } else {
          const to4 = center(g3);
          for (let i = 1; i <= 12; i++) {
            window.dispatchEvent(
              pointer(
                "pointermove",
                from4.x + ((to4.x - from4.x) * i) / 12,
                from4.y + 8 + ((to4.y - from4.y - 8) * i) / 12,
              ),
            );
            await sleep(16);
          }
          window.dispatchEvent(pointer("pointerup", to4.x, to4.y));
          await sleep(300);
          if (!drops.current.some((d) => d.id === "ws-4" && d.target === "g3")) {
            failures.push(`drop onto empty group g3 not reported: ${JSON.stringify(drops.current)}`);
          }
        }

        // Legacy flat-list mode must still expose the ungrouped drop target.
        const flatHost = document.createElement("div");
        document.body.append(flatHost);
        const flatRoot = createRoot(flatHost);
        flatRoot.render(<AiChatSidebar repos={repos} />);
        await sleep(100);
        if (!flatHost.querySelector('[data-workspace-drop-target=""]')) {
          failures.push("flat workspace list lost its ungrouped drop target");
        }
        flatRoot.unmount();
        flatHost.remove();

        // 5. Plain in-section reorder still commits: ws-4 above ws-3 in g2.
        const before = reorders.current.length;
        const row3 = document.querySelector('[data-workspace-id="ws-3"]');
        if (!row3) throw new Error("ws-3 row missing for reorder case");
        const target = center(row3);
        await dragRowTo("ws-4", [target.x, target.y - 6]);
        if (reorders.current.length === before) {
          failures.push("in-section reorder did not commit");
        }
      } catch (error) {
        failures.push(String(error));
      }
      if (cancelled) return;
      setResult(
        JSON.stringify(
          {
            status: failures.length === 0 ? "PASS" : "FAIL",
            failures,
            drops: drops.current,
            reorders: reorders.current,
          },
          null,
          2,
        ),
      );
    }
    void run();
    return () => {
      cancelled = true;
    };
  }, []);

  return (
    <>
      <pre id="result">{result}</pre>
      <div style={{ position: "fixed", top: 0, right: 0, width: 260, height: "100vh" }}>
        <AiChatSidebar
          flat
          repos={repos}
          sections={sections}
          archivedRepos={archivedRepos}
          onReorderWorkspaces={(ids) => {
            reorders.current.push(ids);
          }}
          onDropWorkspaceToSection={(id, target) => {
            drops.current.push({ id, target });
          }}
        />
      </div>
    </>
  );
}

createRoot(document.getElementById("root")!).render(<Test />);
