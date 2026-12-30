import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { usePromptStore } from "@/features/prompts/prompt-store";
import { PromptsPane } from "./PromptsPane";

const state = vi.hoisted(() => ({ active: { workspacePath: "/A" } }));
const ipc = vi.hoisted(() => ({
  promptsDirs: vi.fn(),
  revealInFileManager: vi.fn().mockResolvedValue(undefined),
  updatePrompt: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/features/chat/store", () => ({ useChatStore: (select: (s: typeof state) => unknown) => select(state) }));

let root: Root;
let container: HTMLDivElement;
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.clearAllMocks();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  usePromptStore.setState({ byRoot: Object.fromEntries(["/A", "/B"].map((path) => [
    path, {
      status: "ready", fetchedAt: Date.now(),
      entries: (["global", "workspace"] as const).map((scope) => ({
        name: "same", path: path + "/" + scope, scope, content: scope + path,
      })),
    },
  ])) });
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  usePromptStore.setState({ byRoot: {} });
});

async function show(path: string) {
  state.active.workspacePath = path;
  await act(async () => root.render(<PromptsPane />));
}

function button(key: string) {
  return [...document.querySelectorAll("button")].find((el) => el.textContent === i18n.t(key))!;
}

async function openLocalEditor() {
  const edit = container.querySelectorAll<HTMLButtonElement>('button[aria-label="' + i18n.t("settings.promptEdit") + '"]');
  await act(async () => edit[1].click());
  expect(document.querySelector("textarea")!.value).toBe("workspace/A");
}

it("does not reveal a previous workspace folder after switching roots", async () => {
  const pending = Promise.withResolvers<{ workspace: string; global: string }>();
  ipc.promptsDirs.mockReturnValueOnce(pending.promise);
  await show("/A");
  act(() => button("settings.promptOpenDir").click());
  await show("/B");
  await act(async () => pending.resolve({ workspace: "/A/prompts", global: "/global" }));
  expect(ipc.revealInFileManager).not.toHaveBeenCalled();
});

it("closes the previous workspace's editor instead of applying its path to another workspace", async () => {
  await show("/A");
  await openLocalEditor();
  await show("/B");
  expect(document.querySelector("textarea")).toBeNull();
  expect(ipc.updatePrompt).not.toHaveBeenCalled();
});

it("keeps the failed local draft separate from a global prompt with the same name", async () => {
  await show("/A");
  await openLocalEditor();
  ipc.updatePrompt.mockRejectedValueOnce(new Error("write denied"));
  await act(async () => button("common.confirm").click());
  expect(ipc.updatePrompt).toHaveBeenCalledExactlyOnceWith("/A", "/A/workspace", expect.objectContaining({ content: "workspace/A" }));
  expect(document.querySelector("textarea")?.value).toBe("workspace/A");
  expect(document.body.textContent).toContain("write denied");
  await act(async () => button("common.cancel").click());
  expect(ipc.updatePrompt).toHaveBeenCalledTimes(1);
});

it("freezes the submitted fields until a save has settled", async () => {
  await show("/A");
  await openLocalEditor();
  const pending = Promise.withResolvers<void>();
  ipc.updatePrompt.mockReturnValueOnce(pending.promise);
  await act(async () => button("common.confirm").click());
  const draft = document.querySelector("textarea")!;
  expect(draft.disabled || draft.readOnly).toBe(true);
  await act(async () => pending.reject(new Error("retry")));
  expect(draft.disabled || draft.readOnly).toBe(false);
  expect(draft.value).toBe("workspace/A");
});
