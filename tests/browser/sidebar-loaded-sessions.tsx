import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/sidebar-types";

const repos: AiChatRepo[] = [{
  id: "synthetic",
  label: "合成会话工作区",
  defaultOpen: true,
  threadLimit: 5,
  threads: Array.from({ length: 60 }, (_, index) => ({
    id: `codex/synthetic-${index}`,
    label: `合成会话 ${index + 1}`,
    time: "1m",
  })),
}];

function Harness() {
  const [result, setResult] = useState("检查中");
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
      .filter((item) => /^合成会话 \d+$/.test(item.textContent?.trim() ?? "")).length;
    const run = async () => {
      try {
        await waitFor(() => countRows() === 5);
        const more = findButton("加载更多");
        if (!more) throw new Error("未显示加载更多");
        (more as HTMLButtonElement).click();
        await waitFor(() => countRows() === 55);
        const collapse = findButton("收起已加载的会话，恢复初始列表");
        if (!collapse) throw new Error("未显示树线旁的收束按钮");
        (collapse as HTMLButtonElement).click();
        await waitFor(() => countRows() === 5);
        const workspace = findButton("合成会话工作区");
        if (workspace?.getAttribute("aria-expanded") !== "true") {
          throw new Error("收起加载项时意外折叠了工作区");
        }
        const nextMore = findButton("加载更多");
        if (!nextMore) throw new Error("收束后加载更多入口未恢复");
        (nextMore as HTMLButtonElement).click();
        await waitFor(() => countRows() === 55);
        setResult("PASS");
      } catch (error) {
        setResult(`FAIL: ${error instanceof Error ? error.message : String(error)}`);
      }
    };
    void run();
  }, []);
  return (
    <main className="flex min-h-dvh bg-background-primary-default">
      <div className="flex h-dvh w-[360px] shrink-0"><AiChatSidebar repos={repos} /></div>
      <p data-status={result} className="p-6 text-text-secondary">{result}</p>
    </main>
  );
}

createRoot(document.getElementById("fixture")!).render(<Harness />);
