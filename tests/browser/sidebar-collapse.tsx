// Manual interaction preview for the real AiChatSidebar worktree disclosure.
// Static props only, no app backend or saved conversation; freely expand,
// collapse, scroll, and reverse the animation before it finishes.
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/ai-chat-sidebar";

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
