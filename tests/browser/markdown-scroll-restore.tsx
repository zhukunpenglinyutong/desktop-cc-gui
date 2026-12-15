// Open /tests/browser/markdown-scroll-restore.html with the Vite dev server.
// Renders the real files-feature EditorPane for two Markdown files in the same
// keep-alive surface layout as ChatCenterPane's file tabs, then switches tabs
// through the real files store. Checks that each tab keeps its own scroll
// offset instead of jumping back to the top (#1637). No app, no backend.
import type { ReactNode } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { EditorPane } from "../../src/features/files/EditorPane";
import { useFilesStore } from "../../src/features/files/store";
import type { FileContent } from "../../src/lib/ipc";

const A = "/fixture/scroll-a.md";
const B = "/fixture/scroll-b.md";

function documentText(title: string, marker: string): string {
  const sections = Array.from({ length: 40 }, (_, i) => `
## ${title} · 第 ${i + 1} 节

${marker} 段落 ${i + 1}：这一段只是为了把预览撑得足够高，用来验证切换文件后滚动位置是否还在原处。

| 列 A | 列 B |
| --- | --- |
| ${marker}-${i} | 值 ${i} |

\`\`\`ts
const value${i} = "${marker}-${i}";
\`\`\`
`);
  // A plain-text tail keeps lazy code block layout outside the resize scenario.
  const tail = Array.from({ length: 100 }, (_, i) => `${marker} · ${i + 1}`).join("\n\n");
  return `# ${title}\n\n${sections.join("\n")}\n\n${tail}`;
}

const text = (value: string): FileContent => ({
  kind: "text",
  text: value,
  dataUrl: null,
  truncated: false,
  encoding: "utf-8",
});

useFilesStore.setState({
  openFiles: [A, B],
  fileStates: {
    [A]: { path: A, content: text(documentText("文件 A", "A")), loading: false, error: null, loadNonce: 1 },
    [B]: { path: B, content: text(documentText("文件 B", "B")), loading: false, error: null, loadNonce: 1 },
  },
  activeFilePath: A,
  dirtyPaths: {},
  externalEditorLaunches: {},
});

// Mirrors ChatCenterPane's Surface / SurfaceItem keep-alive classes: inactive
// tabs stay mounted but are absolutely positioned and invisible.
function SurfaceItem({ id, active, children }: { id: string; active: boolean; children: ReactNode }) {
  return (
    <div
      data-pane={id}
      className={`min-h-0 flex-col ${active ? "flex flex-1" : "invisible absolute inset-0"}`}
    >
      {children}
    </div>
  );
}

function Fixture() {
  const activeFilePath = useFilesStore((s) => s.activeFilePath);
  return (
    <div id="surface" className="flex min-w-0 flex-col overflow-hidden bg-background-primary-default relative min-w-0 flex-1 basis-0" style={{ height: "100vh" }}>
      <SurfaceItem id="a" active={activeFilePath === A}>
        <EditorPane path={A} />
      </SurfaceItem>
      <SurfaceItem id="b" active={activeFilePath === B}>
        <EditorPane path={B} />
      </SurfaceItem>
      <output id="result" className="fixed right-2 bottom-2 z-10 rounded bg-black/80 px-3 py-2 font-mono text-xs text-white">
        running
      </output>
    </div>
  );
}

createRoot(document.getElementById("fixture")!).render(<Fixture />);

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const frames = () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
const scroller = (id: string) =>
  document.querySelector<HTMLElement>(`[data-pane="${id}"] [data-markdown-preview-scroll]`);
const write = (value: string) => {
  const el = document.getElementById("result");
  if (el) el.textContent = value;
};

async function waitForScroller(id: string) {
  for (let i = 0; i < 100; i += 1) {
    const el = scroller(id);
    if (el && el.scrollHeight > el.clientHeight * 2) return el;
    await frames();
  }
  throw new Error(`scroller ${id} did not grow`);
}

async function checkResize(a: HTMLElement) {
  const surface = document.getElementById("surface")!;
  surface.style.height = "70vh";
  await frames();
  a.scrollTop = a.scrollHeight;
  await frames();
  const oldBottom = a.scrollTop;
  useFilesStore.getState().activateFile(B);
  await frames();
  if (a.clientHeight >= a.scrollHeight || a.scrollTop === 0) {
    throw new Error("hidden preview lost its scroll box");
  }
  surface.style.height = "100vh";
  await frames();
  useFilesStore.getState().activateFile(A);
  await frames();
  const bottom = a.scrollHeight - a.clientHeight;
  if (bottom >= oldBottom || Math.abs(a.scrollTop - bottom) > 2) {
    throw new Error(`expected shorter scroll range ${oldBottom} -> ${bottom}, got ${a.scrollTop}`);
  }
  const reading = bottom - 200;
  a.scrollTop = reading;
  await frames();
  // Growing the document after the user moved must not revive an old target.
  const content = a.firstElementChild as HTMLElement;
  content.style.paddingBottom = "50vh";
  await frames();
  if (Math.abs(a.scrollTop - reading) > 2) {
    throw new Error(`reader's scroll was overridden: ${reading} -> ${a.scrollTop}`);
  }
  content.style.paddingBottom = "";
}

async function run() {
  try {
    const a = await waitForScroller("a");
    a.scrollTop = 900;
    await frames();
    const beforeA = a.scrollTop;

    useFilesStore.getState().activateFile(B);
    await frames();
    const b = await waitForScroller("b");
    b.scrollTop = 300;
    await frames();
    const beforeB = b.scrollTop;

    useFilesStore.getState().activateFile(A);
    await frames();
    await wait(80);
    const afterA = scroller("a")?.scrollTop ?? -1;

    useFilesStore.getState().activateFile(B);
    await frames();
    await wait(80);
    const afterB = scroller("b")?.scrollTop ?? -1;

    // Leave A visible so the screenshot shows where it landed.
    useFilesStore.getState().activateFile(A);
    await frames();
    await checkResize(a);
    a.scrollTop = beforeA;
    await frames();
    await wait(80);

    const ok = beforeA > 0 && beforeB > 0 &&
      Math.abs(afterA - beforeA) <= 2 && Math.abs(afterB - beforeB) <= 2;
    write(`${ok ? "PASS" : "FAIL"} A ${beforeA}->${afterA} B ${beforeB}->${afterB} resize OK`);
    document.title = ok ? "PASS" : "FAIL";
  } catch (error) {
    write(`FAIL ${String(error)}`);
    document.title = "FAIL";
  }
}

void run();
