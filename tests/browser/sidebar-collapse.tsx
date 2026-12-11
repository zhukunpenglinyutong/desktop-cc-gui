// Open /tests/browser/sidebar-collapse.html with the Vite dev server running.
// Drives the real AiChatSidebar and samples the「WORKTREES」group region frame
// by frame: collapsing the group, re-expanding it, and expanding one worktree
// child row must each move through intermediate heights (the intrinsic-height
// transition), not jump between two values in a single frame. Content must
// stay in the DOM while the region clips shut, so the shrink is visible.
// Static props, no app backend, no saved conversation.
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { AiChatSidebar } from "../../src/components/application/ai-chat/ai-chat-sidebar";
import type { AiChatRepo } from "../../src/components/application/ai-chat/ai-chat-sidebar";

const repos: AiChatRepo[] = [
  {
    id: "ws-parent",
    label: "parent-repo",
    defaultOpen: true,
    threadLimit: 400,
    threads: Array.from({ length: 400 }, (_, index) => ({
      id: `t-parent-${index}`,
      label: `合成会话 ${index + 1}`,
      time: "1m",
    })),
    worktrees: [
      {
        id: "ws-wt-1",
        label: "pr-201-fix",
        worktree: { branch: "pr-201-fix", prNumber: 201 },
        defaultOpen: false,
        threads: [
          { id: "t-wt-1a", label: "worktree thread A", time: "2m" },
          { id: "t-wt-1b", label: "worktree thread B", time: "3m" },
        ],
      },
      {
        id: "ws-wt-2",
        label: "pr-202-fix",
        worktree: { branch: "pr-202-fix", prNumber: 202 },
        threads: [{ id: "t-wt-2a", label: "worktree thread C", time: "4m" }],
      },
    ],
  },
];

interface Sample {
  /** ms since the click, rounded. */
  t: number;
  /** Region height, rounded to 0.1px. */
  h: number;
  /** Whether the region's rows were still in the DOM at this sample. */
  content: boolean;
  /** Computed transition so reduced-motion checks distinguish layout from motion. */
  transition: string;
}

interface HeaderSample {
  t: number;
  height: number;
  top: number;
  transform: string;
  ancestorTransforms: string[];
}

interface BranchSample {
  t: number;
  trunkScale: number;
  cardOpacity: number[];
}

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

function buttonWithText(text: string): HTMLButtonElement {
  const button = [...document.querySelectorAll("button")].find((el) =>
    (el.textContent ?? "").includes(text),
  );
  if (!button) throw new Error(`no button containing "${text}"`);
  return button;
}

/** The「WORKTREES · n」group root: group header row's parent. Its height owns
 *  both the header and the animated children region below it. */
function groupRoot(): HTMLElement {
  const header = buttonWithText("Worktrees");
  const root = header.parentElement?.parentElement;
  if (!root) throw new Error("no group root above the Worktrees header");
  return root;
}

/** The child row's own collapse region (a sibling of the row, inside the
 *  row wrapper). */
function childRegion(label: string): HTMLElement {
  const button = buttonWithText(label);
  const wrapper = button.parentElement?.parentElement;
  const region = wrapper?.querySelector<HTMLElement>("[data-sidebar-disclosure]");
  if (!wrapper || !region) throw new Error(`no collapse region beside ${label}`);
  return region;
}

function repoThreadRegion(label: string): HTMLElement {
  const button = [...document.querySelectorAll("button[aria-expanded]")].find((item) =>
    item.textContent?.includes(label),
  );
  const wrapper = button?.parentElement?.parentElement;
  const region = wrapper?.querySelector<HTMLElement>("[data-sidebar-disclosure]");
  if (!wrapper || !region) throw new Error(`no conversation disclosure for ${label}`);
  return region;
}

function workspaceHeader(label: string): HTMLElement {
  const button = [...document.querySelectorAll("button[aria-expanded]")].find((item) =>
    item.textContent?.includes(label),
  );
  const header = button?.closest<HTMLElement>("[data-sidebar-workspace-header]");
  if (!header) throw new Error(`no workspace header for ${label}`);
  return header;
}

function headerRecorder(header: HTMLElement): { samples: HeaderSample[]; record: () => void } {
  const samples: HeaderSample[] = [];
  const start = performance.now();
  const record = () => {
    const rect = header.getBoundingClientRect();
    const ancestorTransforms: string[] = [];
    for (let node = header.parentElement; node; node = node.parentElement) {
      ancestorTransforms.push(getComputedStyle(node).transform);
    }
    samples.push({
      t: Math.round(performance.now() - start),
      height: rect.height,
      top: rect.top,
      transform: getComputedStyle(header).transform,
      ancestorTransforms,
    });
  };
  return { samples, record };
}

function assertHeaderInvariant(samples: HeaderSample[], failures: string[], label: string) {
  const first = samples[0];
  if (!first) {
    failures.push(`${label}: no header samples`);
    return;
  }
  const changed = samples.find((sample) =>
    Math.abs(sample.height - first.height) > 0.05 ||
    Math.abs(sample.top - first.top) > 0.05 ||
    sample.transform !== first.transform ||
    sample.ancestorTransforms.some((transform, index) => transform !== first.ancestorTransforms[index]),
  );
  if (changed) {
    failures.push(`${label}: header changed at ${changed.t}ms (height ${first.height}→${changed.height}, transform ${first.transform}→${changed.transform})`);
  }
}

function branchRecorder(region: HTMLElement): { samples: BranchSample[]; record: () => void } {
  const samples: BranchSample[] = [];
  const started = performance.now();
  const record = () => {
    const trunk = region.querySelector<HTMLElement>("[data-sidebar-branch-trunk]");
    const trunkTransform = trunk ? new DOMMatrixReadOnly(getComputedStyle(trunk).transform) : null;
    const cards = [...region.querySelectorAll<HTMLElement>("[data-sidebar-branch-card]")].slice(0, 8);
    samples.push({
      t: performance.now() - started,
      trunkScale: trunkTransform?.m22 ?? 0,
      cardOpacity: cards.map((card) => Number.parseFloat(getComputedStyle(card).opacity)),
    });
  };
  return { samples, record };
}

function assertBranchMotion(samples: BranchSample[], failures: string[], label: string, opening: boolean) {
  const trunkValues = samples.map((sample) => sample.trunkScale);
  const trunkMoved = trunkValues.some((value) => value > 0.05) && trunkValues.some((value) => value < 0.95);
  const cardValues = samples.flatMap((sample) => sample.cardOpacity);
  const cardMoved = cardValues.some((value) => value > 0.05) && cardValues.some((value) => value < 0.95);
  if (!trunkMoved) failures.push(`${label}: trunk did not show intermediate scaleY frames`);
  if (!cardMoved) failures.push(`${label}: branch cards did not fade independently through intermediate frames`);
  // The stagger should make adjacent visible cards reach their endpoint at
  // different frames; long-tail rows are capped after the first eight.
  const endpointFrames = samples.map((sample) => sample.cardOpacity.filter((opacity) => opening ? opacity >= 0.99 : opacity <= 0.01).length);
  const distinct = new Set(endpointFrames).size;
  if (distinct < 3) failures.push(`${label}: fewer than three distinct card stagger states were sampled`);
}

/** Record the region height before the click, right after it, and once per
 *  animation frame for `ms`. */
async function sampleHeights(
  region: HTMLElement,
  ms: number,
  click: () => void,
  contentMarker: string,
  recordExtra?: () => void,
): Promise<Sample[]> {
  const samples: Sample[] = [];
  const start = performance.now();
  const markerNode = [...region.querySelectorAll<HTMLElement>("button")].find((button) =>
    button.textContent?.includes(contentMarker),
  );
  const hasContent = () => markerNode?.isConnected === true;
  const record = () => {
    samples.push({
      t: Math.round(performance.now() - start),
      h: Math.round(region.getBoundingClientRect().height * 10) / 10,
      content: hasContent(),
      transition: getComputedStyle(region).transition,
    });
    recordExtra?.();
  };
  record();
  click();
  record();
  await new Promise<void>((resolve) => {
    const tick = () => {
      record();
      if (performance.now() - start >= ms) resolve();
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  return samples;
}

/** Count of sampled heights strictly between the first and last value: an
 *  instant jump yields 0, a transition yields one value per frame. */
function intermediateCount(samples: Sample[]): number {
  if (samples.length === 0) return 0;
  const first = samples[0].h;
  const last = samples[samples.length - 1].h;
  const low = Math.min(first, last);
  const high = Math.max(first, last);
  return samples.filter((s) => s.h > low + 0.5 && s.h < high - 0.5).length;
}

function describe(samples: Sample[]): string {
  const first = samples[0]?.h ?? 0;
  const last = samples[samples.length - 1]?.h ?? 0;
  return `${first} → ${last}px, ${intermediateCount(samples)} intermediate frames of ${samples.length}`;
}

function Harness() {
  const [status, setStatus] = useState("Running…");
  const [details, setDetails] = useState<string[]>([]);

  useEffect(() => {
    let cancelled = false;
    async function run() {
      const failures: string[] = [];
      const lines: string[] = [];
      const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      const expectMotion = (samples: Sample[], description: string) => {
        const intermediates = intermediateCount(samples);
        const valid = reducedMotion
          ? samples.every((sample) => sample.transition === "none")
          : intermediates >= 3;
        if (!valid) {
          failures.push(
            `${description}: expected ${reducedMotion ? "transitions disabled" : "intermediate frames"}, got ${describe(samples)}`,
          );
        }
      };
      await sleep(500);

      // Stress the actual folder icon with a large synthetic session list.
      const threads = repoThreadRegion("parent-repo");
      const header = workspaceHeader("parent-repo");
      const threadOpenHeight = threads.getBoundingClientRect().height;
      if (!threads.textContent?.includes("合成会话 400")) {
        failures.push("synthetic conversation rows were not mounted");
      }
      const collapseHeaderRecorder = headerRecorder(header);
      const collapseBranchRecorder = branchRecorder(threads);
      const threadCollapse = await sampleHeights(
        threads,
        // Ten staggered cards at 260ms + 36ms, plus the 40ms settle: the close
        // has to finish inside the window for the unmount assertion below.
        900,
        () => buttonWithText("parent-repo").click(),
        "合成会话 400",
        () => { collapseHeaderRecorder.record(); collapseBranchRecorder.record(); },
      );
      assertHeaderInvariant(collapseHeaderRecorder.samples, failures, "400-session collapse header");
      assertBranchMotion(collapseBranchRecorder.samples, failures, "400-session collapse", false);
      lines.push(`400-session collapse: ${describe(threadCollapse)}`);
      expectMotion(threadCollapse, "400-session collapse");
      const threadMidClose = threadCollapse.find((sample) => sample.t >= 80);
      if (!reducedMotion && !threadMidClose?.content) {
        failures.push("400-session content unmounted before the close motion finished");
      }
      if (threadCollapse[threadCollapse.length - 1]?.content !== false) {
        failures.push("400-session content remained mounted after close");
      }
      const expandHeaderRecorder = headerRecorder(header);
      const expandBranchRecorder = branchRecorder(threads);
      const threadExpand = await sampleHeights(
        threads,
        // Ten cards at 340ms + 48ms, plus the settle and the remount of 400
        // rows: the list must be back at its open height by the last sample.
        1200,
        () => buttonWithText("parent-repo").click(),
        "合成会话 400",
        () => { expandHeaderRecorder.record(); expandBranchRecorder.record(); },
      );
      assertHeaderInvariant(expandHeaderRecorder.samples, failures, "400-session expand header");
      assertBranchMotion(expandBranchRecorder.samples, failures, "400-session expand", true);
      lines.push(`400-session expand: ${describe(threadExpand)}`);
      expectMotion(threadExpand, "400-session expand");
      if (Math.abs((threadExpand.at(-1)?.h ?? 0) - threadOpenHeight) > 2) {
        failures.push("400-session list did not return to its open height");
      }

      const root = groupRoot();
      const groupOpenHeight = root.getBoundingClientRect().height;
      const groupContentVisible = root.textContent?.includes("pr-201-fix") === true;
      if (!groupContentVisible) failures.push("worktree rows missing before the first click");

      // 1. Collapse the group.
      const collapse = await sampleHeights(
        root,
        600,
        () => buttonWithText("Worktrees").click(),
        "pr-201-fix",
      );
      lines.push(`collapse group: ${describe(collapse)}`);
      expectMotion(collapse, "worktree group collapse");
      if ((collapse[collapse.length - 1]?.h ?? Infinity) > groupOpenHeight - 40) {
        failures.push(`group did not collapse: ${describe(collapse)}`);
      }
      const midClose = reducedMotion
        ? collapse[collapse.length - 1]!
        : (collapse.find((s) => s.t >= 80) ?? collapse[collapse.length - 1])!;
      lines.push(`at ${midClose.t}ms after collapse click → ${midClose.h}px, rows mounted: ${midClose.content}`);
      if (!reducedMotion && !midClose.content) {
        failures.push("rows unmounted before the close animation could show them");
      }
      if (collapse[collapse.length - 1]?.content !== false) {
        failures.push("collapsed rows never left the DOM");
      }

      // 2. Expand the group again — same requirement in the other direction.
      const expand = await sampleHeights(
        root,
        600,
        () => buttonWithText("Worktrees").click(),
        "pr-201-fix",
      );
      lines.push(`expand group: ${describe(expand)}`);
      expectMotion(expand, "worktree group expand");
      if (Math.abs((expand[expand.length - 1]?.h ?? 0) - groupOpenHeight) > 2) {
        failures.push(`group did not return to its open height: ${describe(expand)}`);
      }

      // 3. Expanding one worktree child grows its own region the same way.
      const region = childRegion("pr-201-fix");
      const closedHeight = region.getBoundingClientRect().height;
      const child = await sampleHeights(
        region,
        600,
        () => buttonWithText("pr-201-fix").click(),
        "worktree thread A",
      );
      lines.push(`expand worktree child: ${describe(child)}`);
      expectMotion(child, "worktree child expand");
      if ((child[child.length - 1]?.h ?? 0) <= closedHeight + 10) {
        failures.push(`worktree child threads did not appear: ${describe(child)}`);
      }
      if (!region.textContent?.includes("worktree thread A")) {
        failures.push("worktree child threads missing after expanding the row");
      }

      if (cancelled) return;
      setDetails(lines);
      setStatus(failures.length === 0 ? "PASS" : `FAIL: ${failures.join(" | ")}`);
    }
    void run();
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = status === "PASS";
  return (
    <main className="flex min-h-dvh gap-6 bg-background-primary-default p-6 font-mono text-body-2-regular">
      <div style={{ height: 720 }} className="flex shrink-0">
        <AiChatSidebar repos={repos} />
      </div>
      <div className="max-w-xl">
        <h1 className="mb-3 text-body-1-semibold">Worktree 展开/收起动效验证</h1>
        <p data-status={status} className={passed ? "text-status-green-text" : "text-text-error-primary"}>
          {status}
        </p>
        <ul className="mt-3 list-disc pl-5 text-text-secondary">
          {details.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
        <p className="mt-3 text-text-tertiary">
          PASS 要求每次展开/收起都经过 ≥3 个中间帧高度，且收起过程中内容仍在 DOM 里。
        </p>
      </div>
    </main>
  );
}

// The fixture owns this browser origin. Keep its default-open row independent
// of a previous manual run; the desktop app's saved workspace state is untouched.
localStorage.removeItem("ccgui-next.sidebarExpandedWorkspaces:v1");
createRoot(document.getElementById("fixture")!).render(<Harness />);
