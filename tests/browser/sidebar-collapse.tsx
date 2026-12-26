// Manual interaction preview for the real AiChatSidebar worktree disclosure.
// Static props only, no app backend or saved conversation; freely expand,
// collapse, scroll, and reverse the animation before it finishes.
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/ai-chat-sidebar";

// This fixture verifies normal-motion behavior regardless of the host OS setting.
const nativeMatchMedia = window.matchMedia.bind(window);
window.matchMedia = (query: string) => query === "(prefers-reduced-motion: reduce)"
  ? { ...nativeMatchMedia(query), matches: false }
  : nativeMatchMedia(query);

const repos: AiChatRepo[] = [
  {
    id: "ws-parent",
    label: "parent-repo",
    defaultOpen: true,
    threads: [{ id: "t-parent", label: "parent thread", time: "1m" }],
    worktrees: [
      {
        id: "ws-wt-1",
        label: "pr-201-fix",
        worktree: { branch: "pr-201-fix", prNumber: 201 },
        defaultOpen: false,
        threads: [
          { id: "t-wt-1a", label: "worktree thread A", time: "2m" },
          { id: "t-wt-1b", label: "worktree thread B", time: "3m" },
        ],
      },
      {
        id: "ws-wt-2",
        label: "pr-202-fix",
        worktree: { branch: "pr-202-fix", prNumber: 202 },
        threads: [{ id: "t-wt-2a", label: "worktree thread C", time: "4m" }],
      },
    ],
  },
];

function Harness() {
  const [assertion, setAssertion] = useState("逐帧断言运行中…");
  useEffect(() => {
    const run = async () => {
      const buttons = () => [...document.querySelectorAll<HTMLButtonElement>("button")];
      const group = () => buttons().find((b) => b.textContent?.includes("Worktrees"));
      const child = () => buttons().find((b) => b.getAttribute("aria-label") === "pr-201-fix");
      const sample = async (region: HTMLElement, click: () => void, marker: string) => {
        const hs: number[] = [];
        const content: boolean[] = [];
        const start = performance.now();
        click();
        await new Promise<void>((resolve) => {
          const frame = () => {
            hs.push(region.getBoundingClientRect().height);
            content.push(region.textContent?.includes(marker) ?? false);
            if (performance.now() - start >= 500) resolve(); else requestAnimationFrame(frame);
          };
          requestAnimationFrame(frame);
        });
        const lo = Math.min(hs[0] ?? 0, hs.at(-1) ?? 0);
        const hi = Math.max(hs[0] ?? 0, hs.at(-1) ?? 0);
        const middle = hs.filter((h) => h > lo + 1 && h < hi - 1).length;
        if (middle < 3) throw new Error(`${marker}: only ${middle} intermediate frames`);
        return { middle, content };
      };
      try {
        await new Promise((r) => setTimeout(r, 350));
        const header = group(); if (!header) throw new Error("WORKTREES header missing");
        const root = header.parentElement?.parentElement as HTMLElement;
        const openHeight = root.getBoundingClientRect().height;
        const closing = await sample(root, () => header.click(), "pr-201-fix");
        if (!closing.content[Math.floor(closing.content.length / 2)] || closing.content.at(-1)) throw new Error("group content did not remain mounted through close");
        const reopening = await sample(root, () => group()?.click(), "pr-201-fix");
        if (Math.abs(root.getBoundingClientRect().height - openHeight) > 2) throw new Error("group did not reopen to its initial height");
        const row = child(); if (!row) throw new Error("worktree row missing");
        const rowContainer = row.parentElement;
        const region = rowContainer?.nextElementSibling?.querySelector<HTMLElement>("div[aria-hidden]");
        if (!region) throw new Error("child disclosure region missing");
        // A reload can restore the expanded row from the previous run.
        if (row.getAttribute("aria-expanded") === "true") {
          await sample(region, () => row.click(), "worktree thread A");
        }
        const finalWorktree = buttons().find((b) => b.getAttribute("aria-label") === "pr-202-fix");
        if (!finalWorktree) throw new Error("final worktree row missing");
        // v1.3.0 at the default UI font size, without the optional group + button.
        const headerHeight = header.parentElement?.getBoundingClientRect().height;
        const rowHeight = rowContainer?.getBoundingClientRect().height;
        const rowStep = finalWorktree.getBoundingClientRect().top - row.getBoundingClientRect().top;
        if (headerHeight !== 26 || rowHeight !== 28 || rowStep !== 30) {
          throw new Error(`Worktrees layout: header ${headerHeight}px, row ${rowHeight}px, row step ${rowStep}px`);
        }
        const expansion = await sample(region, () => row.click(), "worktree thread A");
        if (!expansion.content.at(-1)) throw new Error("child threads missing after expand");
        const archive = document.querySelector<HTMLButtonElement>("#sidebar-archived-tab");
        if (!archive) throw new Error("archived header missing");
        if (finalWorktree.getAttribute("aria-expanded") !== "true") finalWorktree.click();
        await new Promise((r) => setTimeout(r, 300));
        const scroll = document.querySelector<HTMLElement>("#sidebar-workspaces-panel");
        if (!scroll) throw new Error("sidebar scroll container missing");
        const archiveRect = archive.getBoundingClientRect();
        const archiveHit = document.elementFromPoint(archiveRect.left + 12, archiveRect.top + archiveRect.height / 2);
        if (archiveRect.left < 0 || archiveRect.right > innerWidth || archiveRect.top < 0 || archiveRect.bottom > innerHeight || archiveHit?.closest("button") !== archive) throw new Error("archived tab is not clickable");
        const finalChild = buttons().find((b) => b.textContent?.includes("worktree thread C"));
        if (!finalChild) throw new Error("final worktree child session missing");
        const assertChildArchiveLayout = (archiveState: string) => {
          finalChild.scrollIntoView({ block: "nearest", behavior: "instant" });
          const childRect = finalChild.getBoundingClientRect();
          const section = finalChild.closest<HTMLElement>("[data-workspace-drop-target]");
          if (!section) throw new Error(`${archiveState} archive: final worktree child has no workspace section`);
          const sectionRect = section.getBoundingClientRect();
          const gap = sectionRect.bottom - childRect.bottom;
          if (childRect.left < 0 || childRect.right > innerWidth || childRect.top < 0 || childRect.bottom > innerHeight || document.elementFromPoint(childRect.left + 12, childRect.top + childRect.height / 2)?.closest("button") !== finalChild) throw new Error(`${archiveState} archive: final worktree child is not clickable: child=${childRect.top}..${childRect.bottom}, section=${sectionRect.top}..${sectionRect.bottom}`);
          if (gap < 0 || gap >= 24) throw new Error(`${archiveState} archive: final child/workspace-section gap ${gap.toFixed(1)}px is not compact`);
        };
        assertChildArchiveLayout("expanded");
        archive.click();
        await new Promise((r) => setTimeout(r, 300));
        const collapsedArchiveRect = archive.getBoundingClientRect();
        if (collapsedArchiveRect.top < 0 || collapsedArchiveRect.bottom > innerHeight || document.elementFromPoint(collapsedArchiveRect.left + 12, collapsedArchiveRect.top + collapsedArchiveRect.height / 2)?.closest("button") !== archive) throw new Error("archived tab is not clickable after switching views");
        document.querySelector<HTMLButtonElement>("#sidebar-workspaces-tab")?.click();
        await new Promise((r) => setTimeout(r, 300));
        assertChildArchiveLayout("after returning from archive tab");
        setAssertion(`PASS — collapse ${closing.middle} frames; reopen ${reopening.middle} frames; child expand ${expansion.middle} frames; archived tab and final child/workspace-section hit targets pass`);
      } catch (error) { setAssertion(`FAIL — ${error instanceof Error ? error.message : String(error)}`); }
    };
    void run();
  }, []);
  return (
    <main className="flex h-dvh gap-6 overflow-hidden bg-background-primary-default p-6 text-body-2-regular">
      <div className="flex h-full shrink-0">
        <AiChatSidebar
          repos={repos}
          archivedRepos={[
            { id: "archived-1", label: "legacy-service", threads: [] },
            { id: "archived-2", label: "prototype-lab", threads: [] },
          ]}
        />
      </div>
      <section className="min-h-0 flex-1 overflow-y-auto rounded-lg bg-background-secondary-default p-4">
        <h1 className="mb-3 text-body-1-semibold">Worktree 动效交互预览</h1>
        <p id="motion-assertion" data-status={assertion.startsWith("PASS") ? "pass" : assertion.startsWith("FAIL") ? "fail" : "running"}>{assertion}</p>
        <p className="mb-4 text-text-secondary">可自由展开与收起工作区、WORKTREES 和 worktree 会话。连续点击可观察动画反向；右侧页面内容可滚动。</p>
        <div className="mb-4 flex items-center gap-2">
          <button id="sample-motion" type="button" className="rounded-md bg-button-primary px-3 py-2 text-body-2-medium text-text-white">采样下一行位移</button>
          <output id="motion-result" className="text-caption-1-regular text-text-secondary">手动开始；不自动触发展开/收起</output>
        </div>
        <div className="flex h-[1200px] items-start rounded-lg bg-background-primary-default p-4 text-text-tertiary">
          页面滚动区域（检查侧栏滚动时顶部快捷项与底部设置是否固定）
        </div>
      </section>
    </main>
  );
}

createRoot(document.getElementById("fixture")!).render(<Harness />);

function installMotionSampler(attempt = 0): void {
  const sampleButton = document.getElementById("sample-motion");
  const output = document.getElementById("motion-result");
  if (!(sampleButton instanceof HTMLButtonElement) || !(output instanceof HTMLOutputElement)) {
    if (attempt < 10) requestAnimationFrame(() => installMotionSampler(attempt + 1));
    return;
  }

  sampleButton.addEventListener("click", async () => {
    const target = document.querySelector<HTMLButtonElement>('button[aria-label="pr-202-fix"]');
    const toggle = document.querySelector<HTMLButtonElement>('button[aria-label="pr-201-fix"]');

    if (!target || !toggle) {
      output.textContent = "找不到两个 worktree 行";
      return;
    }
    const samples: number[] = [];
    const startY = target.getBoundingClientRect().top;
    const wasExpanded = toggle.getAttribute("aria-expanded") === "true";
    const nextState = wasExpanded ? "收起" : "展开";
    output.textContent = `采样中…正在${nextState} pr-201-fix，采样其下 pr-202-fix 的位置变化`;
    let stop = false;
    const sample = () => {
      if (stop) return;
      samples.push(Math.round((target.getBoundingClientRect().top - startY) * 10) / 10);
      requestAnimationFrame(sample);
    };
    requestAnimationFrame(sample);
    toggle.click();
    await new Promise<void>((resolve) => window.setTimeout(resolve, 420));
    stop = true;
    const isExpanded = toggle.getAttribute("aria-expanded") === "true";
    const stateLabel = isExpanded ? "已展开" : "已收起";
    output.textContent = `兄弟行 y 位移（相对起点）：${samples.slice(0, 5).join(" → ")} … ${samples.at(-1)}px；帧数=${samples.length}；pr-201-fix ${stateLabel}，aria-expanded=${toggle.getAttribute("aria-expanded")}`;
  });
}

installMotionSampler();
