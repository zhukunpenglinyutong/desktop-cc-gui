import { vi } from "vitest";

// Keep the conversation and its scoped store real. Each suite still
// controls the timeline and footer boundary it needs to observe.
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/plugins/runtime/loader", () => ({
  notePluginRenderOk: vi.fn(),
  reportPluginCrash: vi.fn(),
}));
vi.mock("@/components/application/ai-chat/cli-menu", () => ({ CliMenu: () => null }));
vi.mock("@/components/application/ai-chat/add-menu", () => ({ AddMenu: () => null }));
vi.mock("@/components/application/ai-chat/permission-menu", () => ({
  PermissionMenu: () => null,
}));
vi.mock("@/features/chat/components/use-branch-switcher", () => ({
  useBranchSwitcher: () => ({}),
}));
vi.mock("@/features/chat/components/use-engine-models", () => ({
  useEngineModels: () => ({
    catalogs: {}, selectedChannels: {}, selectedModels: {}, modelResets: {},
    modelsByEngine: {},
    channelsByEngine: {},
    pendingEngines: {},
    refresh: vi.fn(),
  }),
}));
