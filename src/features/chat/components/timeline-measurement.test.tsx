import { act, useLayoutEffect, useRef } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { SessionScope } from "@/features/chat/split/session-scope";
import { EMPTY_SESSION } from "@/features/chat/store/stream";
import { useTimelineModel, useTimelineVirtualizer } from "@/features/chat/components/use-timeline-model";

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  listen: vi.fn(async () => () => {}),
}));

it.each(["codex", "claude"])("lets React finish mounting %s rows when a measurement changes during commit", async engine => {
  const errors = vi.spyOn(console, "error");
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const root = createRoot(document.createElement("div"));
  const measured = vi.fn();
  function Timeline() {
    const scroll = useRef<HTMLDivElement>(null);
    const model = useTimelineModel(EMPTY_SESSION, true);
    const list = useTimelineVirtualizer(scroll, model);
    useLayoutEffect(() => {
      // Remeasuring a row above the viewport can synchronously notify this
      // virtualizer while React is attaching the row's ref.
      list.options.onChange(list, true);
      measured();
    }, [list]);
    return null;
  }
  try {
    await act(async () => root.render(
      <SessionScope session={{ engine, sessionId: "live", workspacePath: "/ws" }}>
        <Timeline />
      </SessionScope>,
    ));
    expect(measured).toHaveBeenCalledOnce();
    expect(errors).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    errors.mockRestore();
    vi.unstubAllGlobals();
  }
});
