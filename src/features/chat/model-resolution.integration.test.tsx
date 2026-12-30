import { conversationIpc, engine } from "./chat-ipc-test-fixture";
import { act, type ComponentProps, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ipc, type CliConfig, type EngineCatalog, type SessionMeta } from "@/lib/ipc";
import type { CliMenu } from "@/components/application/ai-chat/cli-menu";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import { ChatConversation } from "./components/ChatConversation";
import { useChatStore } from "./store";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/ipc", () => ({ ipc: {
  ...conversationIpc(),
  getCliConfig: vi.fn(),
  listEngineModels: vi.fn(),
  fetchProviderModels: vi.fn(),
} }));
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/plugins/runtime/loader", () => ({
  notePluginRenderOk: vi.fn(), reportPluginCrash: vi.fn(),
}));
vi.mock("@/components/application/ai-chat/add-menu", () => ({ AddMenu: () => null }));
vi.mock("@/components/application/ai-chat/permission-menu", () => ({ PermissionMenu: () => null }));
vi.mock("./components/use-branch-switcher", () => ({ useBranchSwitcher: () => ({}) }));
vi.mock("./components/MessageTimeline", () => ({ MessageTimeline: () => null }));

type Menu = ComponentProps<typeof CliMenu>;
let menu: Menu;
let submit: (text: string) => void;
vi.mock("@/components/application/ai-chat/cli-menu", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/application/ai-chat/cli-menu")>();
  return { ...actual, CliMenu: (props: Menu) => {
    menu = props;
    return <actual.CliMenu {...props} />;
  } };
});
vi.mock("./components/ConversationFooter", () => ({
  ConversationFooter: ({ cliMenu, onSubmit }: {
    cliMenu: ReactNode; onSubmit: typeof submit;
  }) => {
    submit = onSubmit;
    return cliMenu;
  },
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
const pinModels = vi.fn(async () => {});
const initial = useChatStore.getState();
let container: HTMLDivElement;
let root: Root;
let serial = 0;
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  vi.stubGlobal("matchMedia", (media: string) => ({
    media, matches: false, addEventListener() {}, removeEventListener() {},
    addListener() {}, removeListener() {},
  }));
  vi.mocked(ipc.sendMessage).mockImplementation(async ({ runId, sessionId }) => ({
    runId: runId!, sessionId,
  }));
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  useChatStore.setState(initial, true);
  vi.unstubAllGlobals();
});

function Pane() {
  const active = useChatStore((state) => state.active);
  const engines = useChatStore((state) => state.engines);
  return <ChatConversation active={active} engines={engines} workspaces={[]}
    startNewChat={vi.fn()} composerInputRef={{ current: null }} />;
}

function catalog(ids: string[], authoritative = true, remote = false): EngineCatalog {
  return { authoritative, remote, models: ids.map((id) => ({ id, provider: id.split("/")[0] })) };
}

async function open(
  id: string, provider: string | null, model: string, config: CliConfig, list: EngineCatalog,
) {
  const workspacePath = list.remote ? "/remote" : "/local";
  const sessionId = "session-" + ++serial;
  const tab = { engine: id, sessionId, workspacePath };
  const key = sessionKey(id, sessionId, workspacePath);
  const row: SessionMeta = {
    ...tab, model, provider, remote: list.remote, remotePath: list.remote ? "/remote/chat" : undefined,
    filePath: "", fileSize: 0, fileMtimeMs: 0, title: "", preview: "",
    createdAt: null, updatedAt: null, messageCount: 1, pinned: false, customTitle: null,
  };
  vi.mocked(ipc.getCliConfig).mockResolvedValue(config);
  vi.mocked(ipc.listEngineModels).mockResolvedValue(list);
  useChatStore.setState({
    active: tab, openTabs: [tab], activeEngine: id, engines: [engine(id, false)],
    sessions: [row], providers: { [id]: provider ?? "desktop-channel" },
    models: { [id]: list.remote ? "desktop-model" : model }, pinModels,
    bySession: { [key]: {
      ...EMPTY_SESSION, historySource: row, activeProvider: provider, requestedModel: model,
      messages: [{ role: "user", text: "question", seq: 1, ts: null }],
    } },
    refreshSessionUsage: vi.fn(async () => {}),
  });
  await act(async () => root.render(<Pane />));
  return { key, tab };
}

const paths = ["send", "queue", "retry"] as const;
async function verify(
  { key, tab }: Awaited<ReturnType<typeof open>>, path: typeof paths[number],
  provider: string | null, model: string,
) {
  const id = tab.engine;
  expect(menu.selectedChannels?.[id]).toBe(provider ?? PSEUDO_LOCAL);
  expect(menu.models[id]).toBe(model);
  if (model) {
    expect(menu.modelsByEngine[id].map((item) => item.id)).toContain(model);
    expect(container.querySelector("button")?.getAttribute("aria-label")).toContain(model);
  }
  expect(pinModels).not.toHaveBeenCalled();
  expect(ipc.sendMessage).not.toHaveBeenCalled();
  if (path === "send") {
    await act(async () => submit("question"));
  } else {
    if (path === "queue") act(() => useChatStore.getState().queueMessage("question", []));
    // A different pane now owns the composer. Only the original tab remains.
    await act(async () => root.render(null));
    useChatStore.setState({ active: null });
    const state = useChatStore.getState();
    const sent = path === "queue"
      ? await state.sendQueuedNow(state.bySession[key].queue[0].id, key)
      : await state.resendLastUser(key);
    expect(sent).toBe(true);
  }
  const calls = vi.mocked(ipc.sendMessage).mock.calls;
  expect(calls).toHaveLength(1);
  expect(calls[0][0]).toMatchObject({ ...tab, providerId: provider, model: model || null, prompt: "question" });
  expect(pinModels).not.toHaveBeenCalled();
  expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
}

describe.each(paths)("DSH provider and channel isolation for %s", (path) => {
  it.each([
    ["partial", "B/shared", "shared", ["A/shared"], false, "B/shared"],
    ["slash", "B/org/two", "org/two", ["A/two", "B/org/two"], true, "B/org/two"],
    ["ambiguous", "shared", "shared", ["A/shared", "B/shared"], true, "shared"],
    ["unique", "org/two", "org/two", ["A/two", "B/org/two"], true, "B/org/two"],
    ["partial name", "shared", "shared", ["A/shared"], false, "shared"],
    ["unique name with ambiguous expansion", "two", "two", ["B/two", "C/B/two"], true, "two"],
  ] as const)("%s catalog", async (_, model, name, ids, complete, expected) => {
    const config = { dsh: { current: "channel-B", providers: {
      "channel-B": { name: "B channel", models: [name] },
    } } } as unknown as CliConfig;
    const session = await open("dsh", "channel-B", model, config, catalog([...ids], complete));
    await verify(session, path, "channel-B", expected);
  });

  it("retains an official selection when the host returns an empty catalog", async () => {
    const session = await open("dsh", PSEUDO_LOCAL, "B/shared", {} as CliConfig, catalog([]));
    await verify(session, path, PSEUDO_LOCAL, "B/shared");
  });

  it("keeps an explicit host default with only a partial result", async () => {
    const session = await open("dsh", PSEUDO_LOCAL, "", {} as CliConfig, catalog(["A/shared"], false));
    expect(menu.modelsByEngine.dsh.map((item) => item.id)).toEqual(["A/shared"]);
    await verify(session, path, PSEUDO_LOCAL, "");
    expect(ipc.rememberSessionModel).toHaveBeenCalledWith("dsh", session.tab.sessionId, "", PSEUDO_LOCAL);
  });
});

describe.each(paths)("final model for %s", (path) => {
  it.each(["claude", "kimi"])("uses the first allowed %s model on a switch with no default", async (id) => {
    const config = { [id]: { current: "A", providers: {
      A: { models: ["old"] }, B: { models: ["chosen-one", "chosen-two"] },
    } } } as unknown as CliConfig;
    const session = await open(id, "A", "old", config, catalog([], false));
    await act(async () => useChatStore.getState().setProvider(id, "B"));
    expect(ipc.rememberSessionProvider).toHaveBeenCalledWith(id, session.tab.sessionId, "B", true);
    await verify(session, path, "B", "chosen-one");
  });

  it("uses the latest authoritative remote catalog without pinning a desktop default", async () => {
    const session = await open("omp", null, "old-remote", {} as CliConfig, catalog(["old-remote"], true, true));
    expect(menu.models.omp).toBe("old-remote");
    vi.mocked(ipc.listEngineModels).mockImplementation(async (_, ws) =>
      ws ? catalog(["remote-current"], true, true) : catalog(["desktop-model"]));
    await act(async () => menu.onRefreshModels?.("omp"));
    await verify(session, path, null, "remote-current");
    expect(useChatStore.getState().models.omp).toBe("desktop-model");
  });
});
