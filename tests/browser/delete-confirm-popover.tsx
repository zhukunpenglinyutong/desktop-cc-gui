// 在 Vite 下打开 /tests/browser/delete-confirm-popover.html。走真实的侧栏、
// 右键菜单和确认框，仅替换会执行删除的 store 动作。
import { useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import type { ChatPageDialog } from "../../src/features/chat/ChatPageDialogs";

localStorage.setItem("ccgui-next.language", "zh");

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function fail(reason: string): never {
  throw new Error(reason);
}

const session = {
  engine: "claude",
  sessionId: "abc-123",
  workspacePath: "/ws/a",
  filePath: "/ws/a/abc-123.jsonl",
  fileSize: 1,
  fileMtimeMs: 1,
  title: "旧标题",
  preview: "",
  createdAt: null,
  updatedAt: Date.now(),
  messageCount: 1,
  pinned: false,
  customTitle: "整理发布脚本",
};

const deleted: string[] = [];

function press(el: HTMLElement) {
  const rect = el.getBoundingClientRect();
  const coords = { bubbles: true, clientX: rect.left + rect.width / 2, clientY: rect.top + rect.height / 2 };
  el.dispatchEvent(new PointerEvent("pointerdown", coords));
  el.dispatchEvent(new PointerEvent("pointerup", coords));
  el.click();
}

async function openDelete(button: HTMLElement, deleteLabel: string) {
  const rect = button.getBoundingClientRect();
  const coords = { bubbles: true, button: 2, clientX: rect.left + 60, clientY: rect.top + rect.height / 2 };
  button.dispatchEvent(new PointerEvent("pointerdown", coords));
  button.dispatchEvent(new MouseEvent("contextmenu", coords));
  await sleep(100);
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
    .find((el) => el.textContent === deleteLabel) ?? fail("delete menu item missing");
  press(item);
  await sleep(100);
  return document.querySelector<HTMLElement>('[role="alertdialog"]') ?? fail("confirm popover missing");
}

function checkPosition(row: DOMRect, panel: DOMRect) {
  const { innerWidth, innerHeight } = window;
  if (panel.left < 0 || panel.top < 0 || panel.right > innerWidth || panel.bottom > innerHeight) {
    fail("popover outside viewport");
  }
  if (row.right + panel.width + 16 <= innerWidth) {
    if (panel.left < row.right || panel.left - row.right > 12 || panel.top > row.top + 1 || panel.bottom < row.bottom) {
      fail(`popover detached from row: row=${JSON.stringify(row)} panel=${JSON.stringify(panel)}`);
    }
  } else if (Math.min(Math.abs(panel.top - row.bottom), Math.abs(row.top - panel.bottom)) > 12) {
    fail("narrow viewport: popover must sit below or above the row");
  }
}

async function main() {
  const { default: i18n } = await import("../../src/lib/i18n");
  const { AiChatSidebar } = await import("../../src/components/application/ai-chat/ai-chat-sidebar");
  const { ChatPageDialogs } = await import("../../src/features/chat/ChatPageDialogs");
  const { useChatSidebar } = await import("../../src/features/chat/use-chat-sidebar");
  const { useChatStore } = await import("../../src/features/chat/store");
  const active = { ...session, sessionId: "other", customTitle: "正在查看的会话", filePath: "/ws/a/other.jsonl" };
  const sessionById = new Map([session, active].map((s) => [`${s.engine}/${s.sessionId}`, s]));
  useChatStore.setState({
    sessions: [session, active],
    workspaces: [{ id: "a", path: "/ws/a", name: "a", sortOrder: 0, lastOpenedAt: null, groupId: null }],
    deleteSession: async (engine, sessionId) => {
      deleted.push(`${engine}/${sessionId}`);
    },
  });

  function Fixture() {
    const [dialog, setDialog] = useState<ChatPageDialog | null>(null);
    const sidebar = useChatSidebar({
      sessionById, setDialog, collapseSidebarOnMobile: () => {}, composerInputRef: { current: null },
    });
    return (
      <>
        <AiChatSidebar
          repos={sidebar.repos}
          activeThreadId="claude/other"
          onThreadAction={sidebar.handleThreadAction}
          onCopyThreadId={sidebar.handleCopyThreadId}
        />
        <ChatPageDialogs dialog={dialog} onClose={() => setDialog(null)} />
      </>
    );
  }

  createRoot(document.getElementById("fixture")!).render(<Fixture />);
  await sleep(350);
  const button = [...document.querySelectorAll("button")]
    .find((el) => el.textContent?.includes(session.customTitle)) ?? fail("thread row missing");
  const row = button.parentElement!;
  const originalFill = getComputedStyle(button).backgroundColor;
  const open = () => openDelete(button, i18n.t("chat.deleteSession"));
  const popover = await open();
  const rowRect = row.getBoundingClientRect();
  const popRect = popover.getBoundingClientRect();
  checkPosition(rowRect, popRect);
  if (!popover.textContent?.includes(session.customTitle) || popover.textContent.includes(active.customTitle)) {
    fail("confirmation must name the right-clicked session");
  }
  if (!popover.textContent?.includes("子代理")) fail("Claude deletion warning missing");
  const description = document.getElementById(popover.getAttribute("aria-describedby") ?? "");
  if (!description?.textContent?.includes("子代理")) fail("missing accessible deletion warning");
  if (getComputedStyle(button).backgroundColor === originalFill) fail("target row not highlighted");
  if (document.querySelector('[aria-current="page"]')?.textContent !== active.customTitle) fail("active row changed");
  const confirm = [...popover.querySelectorAll("button")].find((b) => b.textContent === i18n.t("common.delete"));
  if (!confirm || document.activeElement !== confirm) fail("delete button not focused");

  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  await sleep(200);
  if (document.querySelector('[role="alertdialog"]') || deleted.length) fail("Escape did not cancel");
  if (getComputedStyle(button).backgroundColor !== originalFill) fail("highlight remained after cancellation");

  await open();
  document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, clientX: 5, clientY: 5 }));
  await sleep(100);
  if (document.querySelector('[role="alertdialog"]') || deleted.length) fail("outside press did not cancel");

  await open();
  row.closest('[role="tabpanel"]')!.dispatchEvent(new Event("scroll"));
  await sleep(100);
  if (document.querySelector('[role="alertdialog"]') || deleted.length) fail("sidebar scroll did not cancel");

  const reopened = await open();
  press([...reopened.querySelectorAll("button")].find((b) => b.textContent === i18n.t("common.delete"))
    ?? fail("delete button missing"));
  await sleep(100);
  if (deleted.join() !== "claude/abc-123") fail(`deleteSession calls: ${deleted.join()}`);
  if (document.querySelector('[role="alertdialog"]')) fail("popover stayed open after confirm");

  document.getElementById("result")!.textContent = JSON.stringify({
    status: "PASS", row: [rowRect.right, rowRect.top], panel: [popRect.left, popRect.top], deleted,
  });
}

main().catch((error) => {
  document.getElementById("result")!.textContent = JSON.stringify({ status: "FAIL", error: String(error) });
});
