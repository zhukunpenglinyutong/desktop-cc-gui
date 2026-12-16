// 真实侧栏组件与示例入口；原生 IPC 不访问用户数据。
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { sidebarNavRegistry } from "@ccgui/plugin-sdk";
import "../../src/index.css";
import "../../src/lib/i18n";
import { SidebarFooter, SidebarPrimaryNav } from "../../src/components/application/ai-chat/sidebar-chrome";

const names = Array.from({ length: 9 }, (_, index) => `插件入口 ${index + 1}`);
function Fixture() {
  const [count, setCount] = useState(9);
  const [mount, setMount] = useState(0);
  const [notice, setNotice] = useState("尚未打开页面");
  useEffect(() => {
    const disposers = names.slice(0, count).map((name, index) => sidebarNavRegistry.register({
      id: `plugin:sidebar-preview:${index}`,
      label: () => name,
      badge: index === 1 ? () => 3 : undefined,
      onOpen: () => setNotice(`已打开${name}`),
    }));
    return () => disposers.forEach((dispose) => dispose());
  }, [count]);
  useEffect(() => {
    const timer = window.setTimeout(() => {
      const settings = [...document.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent?.includes("设置"));
      const workspace = document.getElementById("workspace-scroll");
      const settingsRect = settings?.getBoundingClientRect();
      const hitTarget = settingsRect ? document.elementFromPoint(settingsRect.left + 12, settingsRect.top + settingsRect.height / 2) : null;
      const hit = !!settings && !!hitTarget && settings.contains(hitTarget);
      const workspaceHeight = workspace?.getBoundingClientRect().height ?? 0;
      const fixture = document.getElementById("fixture")!;
      const bounds = fixture.getBoundingClientRect();
      const constrained = Math.abs(bounds.width - 900) < 1 && Math.abs(bounds.height - 600) < 1;
      const visible = !!settingsRect && settingsRect.top >= 0 && settingsRect.bottom <= innerHeight;
      if (settings && workspace && constrained && visible && hit && workspaceHeight > 100) {
        flushSync(() => settings.click());
        if (document.body.innerText.includes("已打开设置")) setNotice(`PASS — 900×600 容器内设置可见可点击；工作区 ${Math.round(workspaceHeight)}px`);
        else setNotice("FAIL — 设置按钮点击未触发");
      } else setNotice(`FAIL — constrained=${constrained} visible=${visible} hit=${hit}；工作区 ${Math.round(workspaceHeight)}px`);
    }, 700);
    return () => clearTimeout(timer);
  }, []);
  return (
    <div id="fixture" className="h-[600px] w-[900px] max-h-dvh max-w-[100vw] overflow-hidden bg-background-primary-default p-8 text-text-primary">
      <h1 className="text-title-2-semibold">侧栏插件导航</h1>
      <p className="my-4 text-body-2-regular">拖动图标、点击行尾箭头，或增减入口；刷新检查独立保存的顺序与折叠状态。</p>
      <div className="mb-6 flex flex-wrap gap-4">
        <button onClick={() => setCount((value) => Math.min(9, value + 1))}>增加入口</button>
        <button onClick={() => setCount((value) => Math.max(0, value - 1))}>移除末项</button>
        <button onClick={() => setMount((value) => value + 1)}>重新挂载导航</button>
        <span>入口数：{count}</span>
      </div>
      <div className="flex gap-8">
        <aside className="flex h-[390px] w-72 shrink-0 flex-col rounded-xl border border-border-button-default p-3">
          <SidebarPrimaryNav key={mount}
            onNewSession={() => setNotice("新建会话")}
            onOpenPlugins={() => setNotice("已打开插件中心")}
            onNewBrowser={() => setNotice("新建浏览器")}
            onOpenMission={() => setNotice("任务工作台")}
          />
          <div id="workspace-scroll" className="min-h-0 flex-1 overflow-y-auto"><p className="mt-6 text-text-tertiary">工作区列表</p></div><SidebarFooter onOpenSettings={() => setNotice("已打开设置")} />
        </aside>
        <div role="status">{notice}</div>
      </div>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<Fixture />);
