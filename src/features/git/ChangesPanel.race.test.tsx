import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useFilesStore } from "@/features/files/store";
import { errorText } from "@/lib/errors";
import { ipc, type GitCommitExpectation, type GitStatus } from "@/lib/ipc";
import { ChangesPanel } from "./ChangesPanel";
import { useGitStore } from "./store";

vi.mock("react-i18next", async (original) => ({
  ...await original<typeof import("react-i18next")>(),
  useTranslation: () => ({
    t: (key: string, opts?: { count: number }) =>
      key === "git.commitWithCount" ? `Commit (${opts?.count})` : key,
  }),
}));
vi.mock("@/components/dialogs", () => ({
  ConfirmDialog: ({ onConfirm, onCancel }: { onConfirm: () => void; onCancel: () => void }) => (
    <>
      <button onClick={onConfirm}>confirm</button>
      <button onClick={onCancel}>cancel</button>
    </>
  ),
}));

// Exercise the real store and panel. Git commits the whole index, regardless
// of which boxes are checked. A later edit can put a path in both groups.
const A = "A.ts", B = "B.ts";
const index = new Set<string>();
const unstaged = new Set<string>();
const commits: string[][] = [];

function status(): GitStatus {
  const file = (path: string) => ({ path, status: "modified" });
  return {
    branch: "main",
    staged: Array.from(index, file),
    unstaged: Array.from(unstaged, file),
    untracked: [],
  };
}

function applyPlan(plan?: GitCommitExpectation) {
  for (const file of plan?.toUnstage ?? []) {
    index.delete(file);
    unstaged.add(file);
  }
  for (const file of plan?.toStage ?? []) {
    index.add(file);
    unstaged.delete(file);
  }
}

function commitIndex() {
  commits.push([...index]);
  index.clear();
  return "mock-sha";
}

function mockRepository() {
  commits.length = 0;
  index.clear();
  unstaged.clear();
  unstaged.add(A).add(B);
  vi.spyOn(useFilesStore.getState(), "refreshTree").mockResolvedValue(undefined);
  vi.spyOn(ipc, "gitBranches").mockResolvedValue([]);
  vi.spyOn(ipc, "gitStatus").mockImplementation(async () => status());
  vi.spyOn(ipc, "gitStage").mockImplementation(async (_, files) => {
    for (const file of files) {
      index.add(file);
      unstaged.delete(file);
    }
  });
  vi.spyOn(ipc, "gitUnstage").mockImplementation(async (_, files) => {
    for (const file of files) {
      index.delete(file);
      unstaged.add(file);
    }
  });
  vi.spyOn(ipc, "gitCommit").mockImplementation(async (_, _message, plan) => {
    applyPlan(plan);
    return commitIndex();
  });
}

let host: HTMLDivElement, root: Root;
const releasePending = new Set<() => void>();

function delayStatus() {
  const { promise, resolve } = Promise.withResolvers<GitStatus>();
  releasePending.add(() => resolve(status()));
  const finish = (response = status()) => act(async () => { resolve(response); });
  return { promise, finish };
}

const checkbox = (path: string) => host.querySelector<HTMLInputElement>(`input[aria-label="${path}"]`)!;
const action = (key: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${key}"]`)!;
function button(text: string) {
  const match = Array.from(host.querySelectorAll("button")).find(b => b.textContent === text);
  if (!match) throw new Error(`Missing button: ${text}`);
  return match;
}
const click = (element: HTMLElement) => act(async () => { element.click(); });

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mockRepository();
  useGitStore.setState(useGitStore.getInitialState());
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => { root.render(<ChangesPanel workspacePath="/repo" repoPath="/repo" />); });
  const el = host.querySelector("textarea")!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(el, "demo");
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
});

afterEach(async () => {
  act(() => root.unmount());
  await act(async () => {
    for (const release of releasePending) release();
    releasePending.clear();
  });
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function stageAThenSelectOnlyB() {
  const before = status();
  const old = delayStatus();
  const fresh = delayStatus();
  vi.mocked(ipc.gitStatus).mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
  await click(action("common.refresh"));
  await click(action("git.stage"));
  expect([...index]).toEqual([A]);
  expect(checkbox(A).checked).toBe(true);
  await click(checkbox(A));
  await click(checkbox(B));
  expect(button("Commit (1)").disabled).toBe(false);
  await old.finish(before);
  return fresh.finish;
}

it("ignores a manual refresh issued after auto-stage but before the commit finished", async () => {
  const gate = Promise.withResolvers<void>();
  releasePending.add(gate.resolve);
  vi.mocked(ipc.gitCommit).mockImplementationOnce((_, _message, plan) => {
    applyPlan(plan);
    return gate.promise.then(commitIndex);
  });
  await click(checkbox(A));
  await click(button("Commit (1)"));
  const staged = status();
  expect(ipc.gitCommit).toHaveBeenCalledTimes(1);
  expect([...index]).toEqual([A]);
  const intermediate = delayStatus();
  vi.mocked(ipc.gitStatus).mockReturnValueOnce(intermediate.promise);
  await click(action("common.refresh"));
  await act(async () => { gate.resolve(); });
  expect(commits).toEqual([[A]]);
  expect(checkbox(A)).toBeNull();
  await intermediate.finish(staged);
  expect(checkbox(A)).toBeNull();
  expect(checkbox(B)).not.toBeNull();
});

it("keeps A unchecked after a delayed stage refresh, including subsequent edits to A", async () => {
  const finish = await stageAThenSelectOnlyB();
  unstaged.add(A);
  await finish();
  expect(checkbox(A).checked).toBe(false);
  expect(checkbox(B).checked).toBe(true);
  await click(button("Commit (1)"));
  expect(commits).toEqual([]);
  await click(button("confirm"));
  expect(ipc.gitStage).toHaveBeenCalledTimes(1); // manual staging of A only
  expect(ipc.gitCommit).toHaveBeenCalledWith("/repo", "demo", {
    branch: "main", files: [B], toStage: [B], toUnstage: [A], deletions: [],
  });
  expect(commits).toEqual([[B]]);
  expect([...unstaged]).toEqual([A]);
});

it("never commits A on a click during refresh and leaves the index alone on cancel", async () => {
  const finish = await stageAThenSelectOnlyB();
  await click(button("Commit (1)"));
  expect(commits).toEqual([]);
  await click(button("cancel"));
  await finish();
  expect(ipc.gitUnstage).not.toHaveBeenCalled();
  expect(commits).toEqual([]);
  expect([...index]).toEqual([A]);
  expect([...unstaged]).toEqual([B]);
});

it("does not select externally staged A during a commit of B or after cancellation", async () => {
  await click(checkbox(B));
  index.add(A);
  unstaged.delete(A);
  await click(button("Commit (1)"));
  expect(checkbox(A).checked).toBe(false);
  expect(checkbox(B).checked).toBe(true);
  await click(button("cancel"));
  expect(checkbox(A).checked).toBe(false);
  expect(checkbox(B).checked).toBe(true);
  expect(button("Commit (1)").disabled).toBe(false);
  expect([...index]).toEqual([A]);
  expect(commits).toEqual([]);
});

it("still selects a file newly staged outside the panel on an ordinary refresh", async () => {
  index.add(A);
  unstaged.delete(A);
  await click(action("common.refresh"));
  expect(checkbox(A).checked).toBe(true);
  expect(checkbox(B).checked).toBe(false);
});

it("does not reuse confirmation when another staged file replaces A", async () => {
  await click(action("git.stage"));
  await click(checkbox(A));
  await click(checkbox(B));
  await click(button("Commit (1)"));
  index.delete(A);
  unstaged.add(A);
  index.add("C.ts");
  await click(button("confirm"));
  expect(ipc.gitUnstage).not.toHaveBeenCalled();
  expect(commits).toEqual([]);
  expect([...index]).toEqual(["C.ts"]);
  expect(host.textContent).toContain(errorText("GIT_COMMIT_CHANGED"));
});

it.each(["selection", "workspace", "branch"])(
  "abandons a pending commit if the %s changes during preflight",
  async (change) => {
    await click(checkbox(B));
    const read = delayStatus();
    vi.mocked(ipc.gitStatus).mockReturnValueOnce(read.promise);
    await click(button("Commit (1)"));
    const response = status();
    if (change === "selection") await click(checkbox(B));
    if (change === "workspace") {
      await act(async () => { root.render(<ChangesPanel workspacePath="/other" repoPath="/other" />); });
    }
    if (change === "branch") response.branch = "other";
    await read.finish(response);
    expect(ipc.gitStage).not.toHaveBeenCalled();
    expect(commits).toEqual([]);
    if (change === "selection") expect(checkbox(B).checked).toBe(false);
  },
);

it("stops before changing the index if the commit status check fails", async () => {
  await click(checkbox(B));
  vi.mocked(ipc.gitStatus).mockRejectedValueOnce(new Error("status failed"));
  await click(button("Commit (1)"));
  expect(ipc.gitStage).not.toHaveBeenCalled();
  expect(commits).toEqual([]);
  expect(host.textContent).toContain("status failed");
  await click(button("git.retryStatus"));
  expect(host.querySelector("textarea")!.value).toBe("demo");
  expect(checkbox(B).checked).toBe(true);
});

it.each(["worktree", "index"])("stops if a staged file disappears from the %s during preflight and keeps the draft", async source => {
  await click(action("git.stage"));
  await click(checkbox(B));
  const deleted = { path: A, status: "deleted" };
  vi.mocked(ipc.gitStatus).mockResolvedValueOnce(source === "worktree"
    ? { ...status(), unstaged: [deleted, ...status().unstaged] }
    : { ...status(), staged: [deleted], untracked: [{ path: A, status: "added" }] },
  );
  await click(button("Commit (2)"));
  expect(ipc.gitCommit).not.toHaveBeenCalled();
  expect(ipc.gitStage).toHaveBeenCalledTimes(1);
  expect([...index]).toEqual([A]);
  expect(host.textContent).toContain(errorText("GIT_COMMIT_CHANGED"));
  expect(host.querySelector("textarea")!.value).toBe("demo");
});
