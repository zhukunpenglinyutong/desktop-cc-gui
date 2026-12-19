import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import type { DirEntry } from "../../src/lib/ipc";
import { ipc } from "../../src/lib/ipc";
import { FilesPanel } from "../../src/features/files/FilesPanel";
import { fileTreeWorkspaceKey, useFilesStore } from "../../src/features/files/store";
import { useFileTreePreferencesStore } from "../../src/features/files/tree-preferences";
import "../../src/index.css";
import "../../src/lib/i18n";

const A = "/fixture/tree-a";
const B = "/fixture/tree-b";
const LONG = "/fixture/tree-long";
const LOADING = "/fixture/tree-loading";
const ERROR = "/fixture/tree-error";
const dir = (name: string, ignored = false): DirEntry => ({ name, isDir: true, size: 0, mtimeMs: 0, ignored });
const file = (name: string): DirEntry => ({ name, isDir: false, size: 1, mtimeMs: 0 });
const tree: Record<string, DirEntry[]> = {
  [A]: [dir("a"), dir("src"), dir(".github"), dir(".claude"), dir(".git", true), dir("node_modules", true), dir("dist"), dir("build"), dir("target"), file(".env"), file("README.md")],
  [`${A}/a`]: [dir("b")],
  [`${A}/a/b`]: [dir("c")],
  [`${A}/a/b/c`]: [file("leaf.ts")],
  [`${A}/src`]: [dir("generated"), dir("components"), file("trace.log")],
  [`${A}/src/generated`]: [file("out.ts")],
  [`${A}/src/components`]: [file("Widget.tsx")],
  [`${A}/.github`]: [file("workflow.yml")],
  [B]: [dir("src"), dir(".github"), file(".env"), file("trace.log")],
  [`${B}/src`]: [file("app.ts")],
  [`${B}/.github`]: [file("workflow.yml")],
};

tree[LONG] = [dir("deep"), ...Array.from({ length: 200 }, (_, i) => file(`item-${String(i).padStart(3, "0")}.ts`))];
let deepPath = `${LONG}/deep`;
for (let i = 0; i < 24; i++) {
  tree[deepPath] = [dir("nested"), file(`level-${i}.ts`)];
  deepPath += "/nested";
}
tree[deepPath] = [file("deepest.ts")];

if (new URLSearchParams(location.search).has("reset")) {
  localStorage.removeItem(fileTreeWorkspaceKey(A));
  localStorage.removeItem(fileTreeWorkspaceKey(B));
  for (const path of [LONG, LOADING, ERROR]) localStorage.removeItem(fileTreeWorkspaceKey(path));
}

const reads: string[] = [];
let finishLoading: (() => void) | undefined;
let rootReadError = true;
ipc.listDir = async (path) => {
  reads.push(path);
  window.dispatchEvent(new Event("fixture-tree-read"));
  if (path === LOADING) {
    const { promise, resolve } = Promise.withResolvers<void>();
    finishLoading = resolve;
    await promise;
  }
  if (path === ERROR && rootReadError) throw new Error("Fixture root listing failed");
  return tree[path] ?? [];
};
ipc.gitTreeStatus = async () => ({ repositories: [], fileColors: {} });

declare global {
  interface Window {
    __fileTreeFixture: {
      reads: string[];
      state: () => Pick<ReturnType<typeof useFilesStore.getState>, "root" | "expanded">;
    };
  }
}

window.__fileTreeFixture = {
  reads,
  state: () => {
    const { root, expanded } = useFilesStore.getState();
    return { root, expanded };
  },
};

function Fixture() {
  const [workspacePath, setWorkspacePath] = useState(A);
  const [readCount, setReadCount] = useState(0);
  const [narrow, setNarrow] = useState(false);
  const [hidden, setHidden] = useState(false);
  const [layout, setLayout] = useState<object | null>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const expanded = useFilesStore((s) => s.expanded);
  const hideIgnored = useFileTreePreferencesStore((s) => s.hideIgnored);
  useEffect(() => {
    const onRead = () => setReadCount(reads.length);
    window.addEventListener("fixture-tree-read", onRead);
    return () => window.removeEventListener("fixture-tree-read", onRead);
  }, []);
  return (
    <div className="flex h-screen flex-col bg-background-primary-default text-text-primary">
      <div className="flex shrink-0 flex-wrap gap-2 border-b border-border-button-default p-2">
        <button type="button" onClick={() => setWorkspacePath(A)}>工作区 A</button>
        <button type="button" onClick={() => setWorkspacePath(B)}>工作区 B</button>
        <button type="button" onClick={() => useFileTreePreferencesStore.setState({ hideIgnored: !hideIgnored })}>Git 忽略隐藏：{hideIgnored ? "开" : "关"}</button>
        <button id="long-tree" type="button" onClick={() => setWorkspacePath(LONG)}>长列表</button>
        <button id="deep-tree" type="button" onClick={() => {
          setWorkspacePath(LONG);
          useFilesStore.getState().setRoot(LONG);
          const children = Object.fromEntries(Object.entries(tree).filter(([path]) => path === LONG || path.startsWith(`${LONG}/`)));
          useFilesStore.setState({ children, expanded: Object.fromEntries(Object.keys(children).map((path) => [path, true as const])) });
        }}>深层目录</button>
        <button id="narrow-panel" type="button" onClick={() => setNarrow(!narrow)}>窄面板：{narrow ? "开" : "关"}</button>
        <button id="toggle-panel" type="button" onClick={() => setHidden(!hidden)}>面板：{hidden ? "隐藏" : "显示"}</button>
        <button id="scroll-top" type="button" onClick={() => panelRef.current?.querySelector("[data-file-tree-scroll]")?.scrollTo({ top: 0, left: 0 })}>滚到顶部</button>
        <button id="scroll-bottom" type="button" onClick={() => {
          const scroll = panelRef.current?.querySelector("[data-file-tree-scroll]");
          scroll?.scrollTo({ top: scroll.scrollHeight });
        }}>滚到底部</button>
        <button id="scroll-right" type="button" onClick={() => {
          const scroll = panelRef.current?.querySelector("[data-file-tree-scroll]");
          scroll?.scrollTo({ left: scroll.scrollWidth });
        }}>横向滚到底</button>
        <button id="loading-root" type="button" onClick={() => setWorkspacePath(LOADING)}>加载中根目录</button>
        <button id="finish-loading" type="button" onClick={() => finishLoading?.()}>完成加载</button>
        <button id="error-root" type="button" onClick={() => { rootReadError = true; setWorkspacePath(ERROR); }}>错误根目录</button>
        <button id="recover-root" type="button" onClick={() => { rootReadError = false; void useFilesStore.getState().refreshTree(); }}>恢复并刷新</button>
        <button id="measure-layout" type="button" onClick={() => {
          const roots = panelRef.current?.querySelectorAll("[data-file-tree-root]");
          const header = roots?.[0]?.getBoundingClientRect();
          const scroll = panelRef.current?.querySelector("[data-file-tree-scroll]");
          const viewport = scroll?.getBoundingClientRect();
          const first = scroll?.querySelector('[data-index="0"]')?.getBoundingClientRect();
          setLayout({ rootCount: roots?.length, rootTop: header?.top, rootBottom: header?.bottom, rootLeft: header?.left, viewportTop: viewport?.top, firstChildTop: first?.top, scrollTop: scroll?.scrollTop, scrollLeft: scroll?.scrollLeft, scrollHeight: scroll?.scrollHeight, clientHeight: scroll?.clientHeight });
        }}>读取布局</button>
      </div>
      <pre id="readout" className="fixed bottom-2 right-2 z-10 max-h-36 max-w-[60vw] overflow-auto rounded bg-background-primary-default p-2 text-xs shadow-dropdown">{JSON.stringify({ workspacePath, readCount, reads, expanded, hideIgnored, layout })}</pre>
      <div ref={panelRef} className="min-h-0 flex-1 border-r border-border-button-default" style={{ width: narrow ? 220 : 360, display: hidden ? "none" : undefined }}>
        <FilesPanel workspacePath={workspacePath} />
      </div>
    </div>
  );
}

const fixtureRoot = createRoot(document.getElementById("fixture")!);
fixtureRoot.render(<Fixture />);
import.meta.hot?.dispose(() => fixtureRoot.unmount());
