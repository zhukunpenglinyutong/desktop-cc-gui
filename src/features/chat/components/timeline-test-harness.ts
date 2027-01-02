import { vi } from "vitest";

// Timeline tests supply the bot catalog through the store and run without a host.
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  listen: vi.fn(async () => () => {}),
  invoke: vi.fn(async (command: string) => { throw new Error("Unexpected IPC: " + command); }),
}));

const searchHarness = vi.hoisted(() => ({
  itemKey: undefined as undefined | ((index: number) => string | number),
  handlers: new Map<string, () => void>(),
  scrollToIndex: vi.fn(),
  scrollMatchIntoView: vi.fn(),
}));

// Word-level scrolling is a no-op in jsdom (no layout); count the calls.
vi.mock("./timeline-search", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./timeline-search")>();
  return {
    ...actual,
    scrollMatchIntoView: (...args: Parameters<typeof actual.scrollMatchIntoView>) =>
      searchHarness.scrollMatchIntoView(...args),
  };
});

vi.mock("@/features/shortcuts/runtime", () => ({
  registerShortcutHandler: (name: string, handler: () => void) => {
    searchHarness.handlers.set(name, handler);
    return () => searchHarness.handlers.delete(name);
  },
}));

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: (options: { count: number; getItemKey: (index: number) => string | number }) => {
    searchHarness.itemKey = options.getItemKey;
    return {
      getVirtualItems: () => Array.from({ length: options.count }, (_, index) => ({ index, key: index, start: index * 72 })),
      getTotalSize: () => options.count * 72,
      measureElement: () => {},
      scrollToIndex: searchHarness.scrollToIndex,
    };
  },
}));

// React's act() environment flag — same setup as Markdown.test.tsx.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

// jsdom has no ResizeObserver (CollapsibleMessage measures with it); stub
// it the same way CollapsibleMessage.test.tsx does.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal("ResizeObserver", ResizeObserverStub);
vi.stubGlobal("IntersectionObserver", ResizeObserverStub);

export { searchHarness, ResizeObserverStub };
