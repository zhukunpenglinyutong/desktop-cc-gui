import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/sidebar-types";

const grouped = new URLSearchParams(location.search).get("grouped") === "true";
const initialCount = grouped ? 10 : 5;
const loadedCount = grouped ? 110 : 55;
const longTitle = "合成会话 1 · " + "这是一个很长的会话标题🚀".repeat(6);
const repos: AiChatRepo[] = [{
  id: "synthetic",
  label: "合成会话工作区",
  defaultOpen: true,
  threadLimit: 5,
  threads: Array.from({ length: 120 }, (_, index) => ({
    id: `${index % 2 === 0 ? "codex" : "claude"}/synthetic-${index}`,
    label: index === 0 ? longTitle : `合成会话 ${index + 1}`,
    engine: index % 2 === 0 ? "codex" : "claude",
    time: "1m",
  })),
}];

function Harness() {
  const [result, setResult] = useState("检查中");
  const [action, setAction] = useState("");
  useEffect(() => {
    const waitFor = (condition: () => boolean) => new Promise<void>((resolve, reject) => {
      const start = performance.now();
      const check = () => {
        if (condition()) resolve();
        else if (performance.now() - start > 2000) reject(new Error("等待状态超时"));
        else requestAnimationFrame(check);
      };
      check();
    });
    const findButton = (label: string) => [...document.querySelectorAll("button")]
      .find((item) => item.getAttribute("aria-label") === label || item.textContent?.trim() === label);
    const countRows = () => [...document.querySelectorAll("button")]
      .filter((item) => item.textContent === longTitle || /^合成会话 \d+$/.test(item.textContent?.trim() ?? "")).length;
    const hitButton = (button: HTMLElement, xOffset: number) => {
      button.scrollIntoView({ block: "center", behavior: "instant" });
      const rect = button.getBoundingClientRect();
      const x = rect.left + xOffset;
      const y = rect.top + rect.height / 2;
      return document.elementFromPoint(x, y)?.closest("button") ?? null;
    };
    const nextFrame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    const run = async () => {
      try {
        await waitFor(() => countRows() === initialCount);
        const header = findButton("合成会话工作区")?.parentElement;
        const boundary = grouped ? findButton("工作区分组") : document.querySelector("aside");
        if (!header || !boundary || header.getBoundingClientRect().right > boundary.getBoundingClientRect().right + 1) {
          throw new Error("长会话标题把工作区操作区挤出了侧栏");
        }
        const title = findButton(longTitle)?.querySelector<HTMLElement>("span[title]");
        if (!title || !title.clientWidth || title.scrollWidth <= title.clientWidth || getComputedStyle(title).textOverflow !== "ellipsis") {
          throw new Error("长会话标题未在行内省略");
        }
        const more = findButton("加载更多");
        if (!more) throw new Error("未显示加载更多");
        if (hitButton(more, 5) !== more) throw new Error("加载更多左侧命中区被收束栏遮挡");
        (hitButton(more, 5) as HTMLButtonElement).click();
        await waitFor(() => countRows() === loadedCount);
        await new Promise((resolve) => setTimeout(resolve, 400));
        const loadedMore = findButton("加载更多");
        if (!loadedMore || hitButton(loadedMore, 5) !== loadedMore) {
          throw new Error("加载后的分页按钮左侧被收束栏遮挡");
        }
        (hitButton(loadedMore, 5) as HTMLButtonElement).click();
        await waitFor(() => countRows() === 120);
        await new Promise((resolve) => setTimeout(resolve, 400));
        const collapse = findButton("收起已加载的会话，恢复初始列表");
        if (!collapse) throw new Error("未显示树线旁的收束按钮");
        const arrow = collapse.querySelector<HTMLElement>("span");
        const scroller = document.querySelector<HTMLElement>("#sidebar-workspaces-panel.overflow-y-auto");
        if (!arrow || !scroller) throw new Error("未找到吸附箭头或侧栏滚动区");
        const scrollStart = scroller.scrollTop;
        scroller.scrollTop = Math.min(scrollStart + 320, scroller.scrollHeight - scroller.clientHeight);
        await nextFrame();
        const stickyOffset = arrow.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
        if (Math.abs(stickyOffset - 4) > 2) throw new Error(`滚动时收束箭头未吸附在顶部（${stickyOffset}px）`);
        scroller.scrollTop = scrollStart;
        await nextFrame();
        if (hitButton(collapse, 14) !== collapse) throw new Error("收束栏自身无法命中");
        (hitButton(collapse, 14) as HTMLButtonElement).click();
        await waitFor(() => countRows() === initialCount);
        const workspace = findButton("合成会话工作区");
        if (workspace?.getAttribute("aria-expanded") !== "true") {
          throw new Error("收起加载项时意外折叠了工作区");
        }
        const nextMore = findButton("加载更多");
        if (!nextMore) throw new Error("收束后加载更多入口未恢复");
        if (hitButton(nextMore, 5) !== nextMore) throw new Error("重新加载入口左侧仍被遮挡");
        (hitButton(nextMore, 5) as HTMLButtonElement).click();
        await waitFor(() => countRows() === loadedCount);
        await new Promise((resolve) => setTimeout(resolve, 400));
        const fewer = findButton("收起");
        if (!fewer || hitButton(fewer, 5) !== fewer) {
          throw new Error("底部收起按钮左侧被收束栏遮挡");
        }
        (hitButton(fewer, 5) as HTMLButtonElement).click();
        await waitFor(() => countRows() === initialCount);
        const finalMore = findButton("加载更多");
        if (!finalMore) throw new Error("底部收起后未恢复加载更多");
        finalMore.click();
        await waitFor(() => countRows() === loadedCount);
        await new Promise((resolve) => setTimeout(resolve, 400));
        if (grouped) {
          const engineGroup = [...document.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
            .find((button) => button.textContent?.includes("Codex"));
          if (!engineGroup) throw new Error("未显示 Codex 引擎分组");
          if (hitButton(engineGroup, 8) !== engineGroup) throw new Error("引擎分组箭头命中区被收束栏遮挡");
          (hitButton(engineGroup, 8) as HTMLButtonElement).click();
          await waitFor(() => engineGroup.getAttribute("aria-expanded") === "false");
          if (!findButton("收起已加载的会话，恢复初始列表")) throw new Error("折叠引擎分组误收束了整个分页");
          engineGroup.click();
          await waitFor(() => engineGroup.getAttribute("aria-expanded") === "true");
        }
        setResult("PASS");
      } catch (error) {
        setResult(`FAIL: ${error instanceof Error ? error.message : String(error)}`);
      }
    };
    void run();
  }, []);
  return (
    <main className="flex min-h-dvh bg-background-primary-default">
      <div className="flex h-dvh shrink-0">
        <AiChatSidebar
          repos={repos}
          sections={grouped ? [{ id: "group", name: "工作区分组", repos }] : undefined}
          onNewSessionInWorkspace={(id) => setAction(`new ${id}`)}
          onRemoveWorkspace={(id) => setAction(`remove ${id}`)}
        />
      </div>
      <p data-status={result} className="p-6 text-text-secondary">{result}</p>
      <output>{action}</output>
    </main>
  );
}

// This isolated fixture owns its origin; seed both modes independently of prior runs.
localStorage.setItem("ccgui-next.sidebarExpandedWorkspaces:v1", JSON.stringify(["synthetic"]));
localStorage.setItem("ccgui-next.sidebarCollapsedGroups:v1", "[]");
localStorage.setItem("ccgui-next.sidebarEngineFilter:v2", JSON.stringify({ hidden: [], grouped }));
createRoot(document.getElementById("fixture")!).render(<Harness />);
