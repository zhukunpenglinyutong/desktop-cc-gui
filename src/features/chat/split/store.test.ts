import * as fc from "fast-check";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useChatStore } from "../store";
import { ipc } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import { EMPTY_SESSION } from "../store/stream";
import { sessionKey, type ActiveSession } from "../store/persistence";
import {
  installSplitSync,
  reconcileLayout,
  SPLIT_LAYOUT_KEY,
  useSplitStore,
} from "./store";
import { listPanes, makeBranch, makePane, solePane } from "./tree";

function session(id: string | null, workspacePath = "/repo", engine = "claude"): ActiveSession {
  return { engine, sessionId: id, workspacePath };
}

function ids(root = useSplitStore.getState().root) {
  return listPanes(root).map((pane) => pane.session?.sessionId ?? null);
}

let focusTab: ReturnType<typeof vi.fn>;

beforeEach(() => {
  localStorage.clear();
  useSplitStore.setState({ root: null, focusedPaneId: null });
  focusTab = vi.fn();
  useChatStore.setState({
    active: session("a"),
    openTabs: [session("a"), session("b"), session("c")],
    focusTab: focusTab as never,
  });
});

describe("reconcileLayout", () => {
  const a = makePane(session("a"));
  const b = makePane(session("b"));
  const root = makeBranch("row", a, b);
  const chat = { active: session("a"), openTabs: [session("a"), session("b"), session("c")] };

  it("drops panes whose tab is gone and collapses to single view", () => {
    const next = reconcileLayout(
      { root, focusedPaneId: b.id, lastActiveKey: "claude/a" },
      { active: session("c"), openTabs: [session("a"), session("c")] },
    );
    // b 的页签没了 → 摘掉 b，只剩 a 一格 → 回单栏。
    expect(next.root).toBeNull();
    expect(next.focusedPaneId).toBeNull();
  });

  it("focuses the pane holding the newly activated session", () => {
    const next = reconcileLayout(
      { root, focusedPaneId: a.id, lastActiveKey: "claude/a" },
      chat,
    );
    // active 没变：不动焦点。
    expect(next.focusedPaneId).toBe(a.id);
    const moved = reconcileLayout(
      { root, focusedPaneId: a.id, lastActiveKey: "claude/a" },
      { ...chat, active: session("b") },
    );
    expect(moved.focusedPaneId).toBe(b.id);
  });

  it("drops a session that is not tiled into the focused pane", () => {
    const next = reconcileLayout(
      { root, focusedPaneId: a.id, lastActiveKey: "claude/a" },
      { ...chat, active: session("c") },
    );
    expect(next.focusedPaneId).toBe(a.id);
    expect(listPanes(next.root!)[0].session?.sessionId).toBe("c");
  });

  it("moves a pending draft into its real session without duplicating", () => {
    const draft = makePane(session(null));
    const other = makePane(session("b"));
    const draftRoot = makeBranch("row", draft, other);
    const next = reconcileLayout(
      {
        root: draftRoot, focusedPaneId: other.id,
        lastActiveKey: sessionKey("claude", null, "/repo"),
        lastOpenTabs: [session(null), session("b")],
      },
      { active: session("a"), openTabs: [session("a"), session("b")] },
    );
    expect(ids(next.root)).toEqual(["a", "b"]);
    expect(next.focusedPaneId).toBe(listPanes(next.root!)[0].id);
  });

  it.each([0, 1])("replaces only native pane %i while its sibling stays selected", (index) => {
    installSplitSync();
    const tabs = [session("first"), session("second")];
    const sibling = tabs[1 - index];
    useChatStore.setState({ active: sibling, openTabs: tabs });
    const panes = tabs.map((tab) => makePane(tab));
    const branch = makeBranch("row", panes[0], panes[1], 0.38);
    const focusedPaneId = panes[1 - index].id;
    useSplitStore.setState({ root: branch, focusedPaneId });
    const replacement = session("edited");
    useChatStore.setState({ openTabs: tabs.map((tab, i) => i === index ? replacement : tab) });
    const next = useSplitStore.getState();
    expect(next.focusedPaneId).toBe(focusedPaneId);
    expect(next.root).toMatchObject({ id: branch.id, ratio: 0.38 });
    const after = listPanes(next.root);
    expect(after[1 - index]).toBe(panes[1 - index]);
    expect(after[index].id).toBe(panes[index].id);
    expect(after[index].session).toBe(replacement);
    expect(JSON.parse(localStorage.getItem(SPLIT_LAYOUT_KEY)!)).toEqual({ root: next.root, focusedPaneId });
    expect(useChatStore.getState().active).toBe(sibling);
  });

  it("keeps the source pane when parking an existing pending tab shortens the strip", async () => {
    installSplitSync();
    const source = { engine: "omp", sessionId: "source", workspacePath: "/repo" };
    const pending = { ...source, sessionId: null };
    const pendingKey = sessionKey("omp", null, "/repo");
    const sibling = session("sibling");
    const owner = makePane(source);
    const other = makePane(sibling);
    useChatStore.setState({
      openTabs: [pending, sibling, source], active: source, activeEngine: "omp",
      drafts: { [pendingKey]: "ordinary" },
      bySession: { "omp/source": { ...EMPTY_SESSION, messages: [
        { seq: 1, role: "user", text: "first", ts: null },
        { seq: 2, role: "user", text: "second", ts: null },
      ] } },
    });
    useSplitStore.setState({ root: makeBranch("row", owner, other), focusedPaneId: owner.id });
    const files = vi.spyOn(ipc, "previewTurnFiles").mockResolvedValue({
      available: true, files: [], incomplete: false, conflicts: [], otherRunning: false,
    });
    try {
      await useChatStore.getState().requestRevert({
        ...source, mode: "edit", text: "second", images: [], forkAnchor: null,
        turnAnchor: { userTextSha256: sha256Hex("second"), seqHint: 2, tailOccurrence: 0 },
      });
      expect(await useChatStore.getState().confirmPendingRevert()).toBe(pendingKey);
      const state = useChatStore.getState();
      expect(state.parkedPendingChats[pendingKey].draft).toBe("ordinary");
      expect(state.openTabs).toEqual([sibling, state.active]);
      expect(state.active).toMatchObject(pending);
      const split = useSplitStore.getState();
      expect(split.focusedPaneId).toBe(owner.id);
      const panes = listPanes(split.root);
      expect(panes[0]).toEqual({ ...owner, session: state.active });
      expect(panes[1]).toBe(other);
      expect(JSON.parse(localStorage.getItem(SPLIT_LAYOUT_KEY)!)).toEqual({ root: split.root, focusedPaneId: owner.id });
    } finally {
      files.mockRestore();
    }
  });

  it("does not assign a closed draft's pane to a neighbor without the previous tabs", () => {
    const draft = makePane(session(null));
    const next = reconcileLayout(
      { root: makeBranch("row", draft, b), focusedPaneId: draft.id, lastActiveKey: sessionKey("claude", null, "/repo") },
      { active: session("a"), openTabs: [session("a"), session("b")] },
    );
    expect(next.root).toBeNull();
  });

  it("leaves a single-pane tree alone", () => {
    const next = reconcileLayout(
      { root: null, focusedPaneId: null, lastActiveKey: "claude/a" },
      chat,
    );
    expect(next).toEqual({ root: null, focusedPaneId: null, lastActiveKey: "claude/a" });
  });
});

describe("split store actions", () => {
  it("splits the single view into two panes", () => {
    useSplitStore.getState().splitPane("solo", "col");
    expect(ids()).toEqual(["a", null]);    const { root, focusedPaneId } = useSplitStore.getState();
    expect(listPanes(root)[1].id).toBe(focusedPaneId);
    expect(JSON.parse(localStorage.getItem(SPLIT_LAYOUT_KEY) ?? "{}").root).toBeTruthy();
  });

  it("drops a session onto a pane edge by splitting it", () => {
    useSplitStore.setState({ root: null, focusedPaneId: null });
    useSplitStore.getState().dropSession("solo", "right", session("b"));
    expect(ids()).toEqual(["a", "b"]);
    expect(focusTab).toHaveBeenCalledWith("claude", "b", "/repo");
  });

  it("dropping the displayed session onto an edge leaves an empty pane", () => {
    useSplitStore.getState().dropSession("solo", "bottom", session("a"));
    expect(ids()).toEqual(["a", null]);
    expect(focusTab).not.toHaveBeenCalled();
  });

  it("moves a tiled session between panes instead of duplicating it", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: left.id,
    });
    useSplitStore.getState().dropSession(left.id, "center", session("b"));
    // b 从右格搬到左格：原格子清空，不是复制两份。
    expect(ids()).toEqual(["b", null]);
    expect(useSplitStore.getState().focusedPaneId).toBe(left.id);
  });

  it("swaps contents when a pane is dropped on another pane's center", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: left.id,
    });
    useSplitStore.getState().dropPane(left.id, right.id, "center");
    expect(ids()).toEqual(["b", "a"]);
  });

  it("closing a pane keeps its tab and returns to single view at the last pane", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: right.id,
    });
    useSplitStore.getState().closePane(left.id);
    expect(useSplitStore.getState().root).toBeNull();
    // 会话仍留在页签里：只动了布局，没有关会话。
    expect(useChatStore.getState().openTabs).toHaveLength(3);
    expect(localStorage.getItem(SPLIT_LAYOUT_KEY)).toBeNull();
  });

  it("focusing an empty pane does not steal the active session", () => {
    const left = makePane(session("a"));
    const empty = makePane(null);
    useSplitStore.setState({
      root: makeBranch("row", left, empty),
      focusedPaneId: left.id,
    });
    useSplitStore.getState().focusPane(empty.id);
    expect(useSplitStore.getState().focusedPaneId).toBe(empty.id);
    expect(focusTab).not.toHaveBeenCalled();
  });

  it("focusing a pane activates its session", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: left.id,
    });
    useSplitStore.getState().focusPane(right.id);
    expect(focusTab).toHaveBeenCalledWith("claude", "b", "/repo");
  });

  it("resetLayout returns to single view", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: left.id,
    });
    useSplitStore.getState().resetLayout();
    expect(useSplitStore.getState().root).toBeNull();
    expect(solePane(useSplitStore.getState().root)).toBeNull();
  });
});

describe("installSplitSync", () => {
  it.each([true, false])("waits for the first restored tab list, including an empty one (has tabs: %s)", (hasTabs) => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    const saved = { root: makeBranch("row", left, right), focusedPaneId: left.id };
    localStorage.setItem(SPLIT_LAYOUT_KEY, JSON.stringify(saved));
    useSplitStore.setState(saved);
    useChatStore.setState({ active: null, openTabs: useChatStore.getInitialState().openTabs });
    installSplitSync();
    expect(ids()).toEqual(["a", "b"]);
    expect(localStorage.getItem(SPLIT_LAYOUT_KEY)).toBe(JSON.stringify(saved));

    useChatStore.setState({ openTabs: hasTabs ? [session("a"), session("b")] : [] });
    if (hasTabs) {
      useChatStore.setState({ active: session("b") });
      expect(ids()).toEqual(["a", "b"]);
      expect(useSplitStore.getState().focusedPaneId).toBe(right.id);
      useChatStore.setState({ openTabs: [] });
      useChatStore.setState({ active: null });
    }
    expect(useSplitStore.getState().root).toBeNull();
    expect(localStorage.getItem(SPLIT_LAYOUT_KEY)).toBeNull();
  });

  it("keeps each tiled session unique and open throughout split, move, select and close sequences", () => {
    installSplitSync();
    const key = (s: ActiveSession) => sessionKey(s.engine, s.sessionId, s.workspacePath);
    focusTab.mockImplementation((engine, id, path) => useChatStore.setState({ active: session(id, path, engine) }));
    const action = fc.record({
      op: fc.constantFrom("split", "drop", "move", "select", "closePane", "closeTab"),
      target: fc.nat(15),
      source: fc.nat(15),
      zone: fc.constantFrom("center", "right", "bottom"),
    });
    fc.assert(fc.property(fc.array(action, { minLength: 3, maxLength: 24 }), (steps) => {
      const tabs = [session("a"), session("b"), session(null), session(null, "/other")];
      useSplitStore.getState().resetLayout();
      useChatStore.setState({ active: tabs[0], openTabs: tabs });
      useSplitStore.getState().splitPane("solo", "row");
      for (const { op, source, target, zone } of steps) {
        const layout = useSplitStore.getState();
        const panes = listPanes(layout.root);
        const pane = layout.root ? panes[target % panes.length].id : "solo";
        const { openTabs, active } = useChatStore.getState();
        const tab = openTabs[source % openTabs.length];
        switch (op) {
          case "split": layout.splitPane(pane, "row"); break;
          case "drop": layout.dropSession(pane, zone, tab); break;
          case "move": if (layout.root) layout.dropPane(panes[source % panes.length].id, pane, zone); break;
          case "closePane": layout.closePane(pane); break;
          case "select": useChatStore.setState({ active: tab }); break;
          case "closeTab": {
            if (openTabs.length === 1) break;
            const remaining = openTabs.filter(t => t !== tab);
            useChatStore.setState({
              openTabs: remaining,
              active: active && key(active) === key(tab) ? remaining[0] : active,
            });
          }
        }
        const { root, focusedPaneId } = useSplitStore.getState();
        const next = listPanes(root);
        if (!root) { expect(focusedPaneId).toBeNull(); continue; }
        expect(next.some(p => p.id === focusedPaneId)).toBe(true);
        if (op === "select" && active && key(active) !== key(tab)) {
          const holder = panes.find(p => p.session && key(p.session) === key(tab));
          expect(focusedPaneId).toBe(holder?.id ?? layout.focusedPaneId);
          expect(next.find(p => p.id === focusedPaneId)?.session).toEqual(tab);
        }
        // Empty panes may repeat. A draft is a real tab identified by engine + workspace.
        const tiled = next.flatMap(p => p.session ? [key(p.session)] : []);
        expect(new Set(tiled).size).toBe(tiled.length);
        expect(useChatStore.getState().openTabs.map(key)).toEqual(expect.arrayContaining(tiled));
      }
    }), { seed: 927, numRuns: 100 });
  });

  it("removes the active tab's pane even when its successor is already tiled", () => {
    installSplitSync();
    useSplitStore.getState().dropSession("solo", "right", session("b"));
    // removeTab publishes the shortened list before activating the next tab.
    useChatStore.setState({ openTabs: [session("b"), session("c")] });
    useChatStore.setState({ active: session("b") });
    expect(useSplitStore.getState().root).toBeNull();
    expect(localStorage.getItem(SPLIT_LAYOUT_KEY)).toBeNull();
  });

  it("drops closed panes together, without mistaking the next tab for the closed draft", () => {
    const draft = session(null);
    const a = session("a");
    const b = session("b");
    const c = session("c");
    useChatStore.setState({ active: draft, openTabs: [draft, a, b, c] });
    installSplitSync();
    useSplitStore.getState().dropSession("solo", "right", b);
    const other = listPanes(useSplitStore.getState().root)[1];
    useSplitStore.getState().dropSession(other.id, "left", c);
    useSplitStore.getState().splitPane(other.id, "row");
    const empty = useSplitStore.getState().focusedPaneId;
    useChatStore.setState({ active: a, openTabs: [a, c] });
    expect(ids()).toEqual(["c", "a"]);
    expect(useSplitStore.getState().focusedPaneId).toBe(empty);
  });

  it("opens an untiled selection in the focused empty pane without replacing the active session", () => {
    installSplitSync();
    useSplitStore.getState().splitPane("solo", "row");
    const empty = useSplitStore.getState().focusedPaneId;
    useChatStore.setState({ active: session("b") });
    expect(ids()).toEqual(["a", "b"]);
    expect(useSplitStore.getState().focusedPaneId).toBe(empty);
  });

  it("keeps a background draft in its pane as its tab gets a native id and a corrected path", () => {
    const draft = session(null, "/old", "agy");
    const a = session("a");
    const native = { ...draft, sessionId: "real" };
    useChatStore.setState({ active: a, openTabs: [a, draft] });
    installSplitSync();
    useSplitStore.getState().dropSession("solo", "right", draft);
    const pane = listPanes(useSplitStore.getState().root)[1];
    useChatStore.setState({ openTabs: [a, native] });
    expect(ids()).toEqual(["a", "real"]);
    const corrected = { ...native, workspacePath: "/correct" };
    useChatStore.setState({ openTabs: [a, corrected] });
    expect(listPanes(useSplitStore.getState().root)[1]).toEqual({ ...pane, session: corrected });
  });

  it("keeps a draft's identity when the live session event precedes the tab update", () => {
    const draft = session(null);
    const b = session("b");
    const native = session("real");
    useChatStore.setState({ active: draft, openTabs: [draft, b] });
    installSplitSync();
    useSplitStore.getState().splitPane("solo", "row");
    const draftPane = listPanes(useSplitStore.getState().root)[0];
    useChatStore.setState({ active: native });
    useChatStore.setState({ openTabs: [native, b] });
    expect(ids()).toEqual(["real", null]);
    expect(useSplitStore.getState().focusedPaneId).toBe(draftPane.id);
  });

  it("follows an engine switch in place but collapses when it merges with another open draft", () => {
    const draft = session(null);
    const codex = session(null, "/repo", "codex");
    const b = session("b");
    useChatStore.setState({ active: draft, openTabs: [draft, b] });
    installSplitSync();
    useSplitStore.getState().dropSession("solo", "right", b);
    const first = listPanes(useSplitStore.getState().root)[0];
    useChatStore.setState({ active: codex, openTabs: [codex, b] });
    expect(listPanes(useSplitStore.getState().root)[0]).toEqual({ ...first, session: codex });
    useChatStore.setState({ openTabs: [codex, b, draft] });
    useChatStore.setState({ active: draft, openTabs: [b, draft] });
    expect(useSplitStore.getState().root).toBeNull();
  });

  it("keeps the layout aligned with tab closes", () => {
    const left = makePane(session("a"));
    const right = makePane(session("b"));
    useSplitStore.setState({
      root: makeBranch("row", left, right),
      focusedPaneId: left.id,
    });
    installSplitSync();
    // 关闭 b 的页签：b 的格子跟着消失，只剩 a → 回单栏。
    useChatStore.setState({
      active: session("a"),
      openTabs: [session("a")],
    });
    expect(useSplitStore.getState().root).toBeNull();
  });
});
