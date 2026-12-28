import { KEY, ACTIVE, recordOf, planMessage, planRows } from "./plan-review-test-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type PlanRespondOutcome, type PlanReview } from "@/lib/ipc";
import { PlanReviewCard } from "./components/PlanReviewCard";
import { PlanReviewDock } from "./components/PlanReviewDock";
import { useChatStore } from "./store";
import { settledRuns } from "./store/engine-events";
import { EMPTY_SESSION } from "./store/stream";
import { runRouting } from "./store/stream";

let container: HTMLDivElement;
let root: Root;

const buttonByText = (needle: string) =>
  [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes(needle),
  );

function seed(record: PlanReview, streaming = true) {
  useChatStore.setState({
    openTabs: [ACTIVE],
    active: ACTIVE,
    bySession: {
      [KEY]: {
        ...EMPTY_SESSION,
        streaming,
        messages: [
          { seq: 1, role: "user", text: "帮我做", ts: null },
          planMessage(record),
        ],
      },
    },
    streamingByKey: streaming ? { [KEY]: true } : {},
  });
}

function approvalAndDeferral() {
  it("approve is enabled on a complete awaiting record and submits the CAS triple", async () => {
    vi.mocked(ipc.respondPlanReview).mockResolvedValue({
      outcome: "applied",
      review: recordOf({ status: "approved", execution: "starting" }),
    });
    act(() => root.render(<PlanReviewDock />));
    const approve = buttonByText("批准并执行") as HTMLButtonElement;
    expect(approve.disabled).toBe(false);
    // The dock shows the execution permission the approval will reuse.
    expect(container.textContent).toContain("沿用执行权限");
    // Default focus must not sit on the dangerous action.
    expect(document.activeElement).not.toBe(approve);
    await act(async () => {
      approve.click();
    });
    expect(vi.mocked(ipc.respondPlanReview)).toHaveBeenCalledWith(
      "p-1",
      1,
      "approve",
      undefined,
    );
    expect(planRows()[0].planReview?.status).toBe("approved");
  });

  it("approve stays disabled on an incomplete record and on a settled one", () => {
    seed(recordOf({ complete: false }));
    act(() => root.render(<PlanReviewDock />));
    expect((buttonByText("批准并执行") as HTMLButtonElement).disabled).toBe(true);
    act(() => root.unmount());

    seed(recordOf({ status: "approved" }));
    root = createRoot(container);
    act(() => root.render(<PlanReviewDock />));
    // A settled revision offers view/copy in the timeline only — no dock.
    expect(buttonByText("批准并执行")).toBeFalsy();
    expect(container.textContent).not.toContain("提出修改");
  });

  it("defer submits without feedback and closes the dock", async () => {
    vi.mocked(ipc.respondPlanReview).mockResolvedValue({
      outcome: "applied",
      review: recordOf({ status: "deferred" }),
    });
    act(() => root.render(<PlanReviewDock />));
    await act(async () => {
      buttonByText("暂不执行")!.click();
    });
    expect(vi.mocked(ipc.respondPlanReview)).toHaveBeenCalledWith(
      "p-1",
      1,
      "defer",
      undefined,
    );
    expect(planRows()[0].planReview?.status).toBe("deferred");
    // The click must have a visible effect: defer settles this approval
    // round, so the dock collapses (the plan stays resumable from its card).
    expect(buttonByText("批准并执行")).toBeFalsy();
    expect(buttonByText("暂不执行")).toBeFalsy();
  });
}

function feedbackAndReopening() {
  it("a deferred card's 继续审批 reopens the dock; a landed decision closes it", async () => {
    const deferred = recordOf({ status: "deferred" });
    seed(deferred);
    act(() =>
      root.render(
        <>
          <PlanReviewCard message={planMessage(deferred)} />
          <PlanReviewDock />
        </>,
      ),
    );
    // Deferred alone does not mount the dock — the round was settled.
    expect(buttonByText("批准并执行")).toBeFalsy();
    expect(container.textContent).toContain("已暂不执行");
    const resume = buttonByText("继续审批") as HTMLButtonElement;
    expect(resume).toBeTruthy();
    await act(async () => {
      resume.click();
    });
    expect(useChatStore.getState().bySession[KEY].planReviewResume).toBe("p-1:1");
    // The dock is back with the full decision set.
    expect(buttonByText("批准并执行")).toBeTruthy();
    expect(buttonByText("提出修改")).toBeTruthy();

    vi.mocked(ipc.respondPlanReview).mockResolvedValue({
      outcome: "applied",
      review: recordOf({ status: "approved", execution: "starting" }),
    });
    await act(async () => {
      buttonByText("批准并执行")!.click();
    });
    expect(planRows()[0].planReview?.status).toBe("approved");
    expect(useChatStore.getState().bySession[KEY].planReviewResume).toBeNull();
    expect(buttonByText("批准并执行")).toBeFalsy();
  });

  it("request-changes requires non-empty feedback; Enter never submits", async () => {
    vi.mocked(ipc.respondPlanReview).mockResolvedValue({
      outcome: "applied",
      review: recordOf({ status: "changes_requested" }),
    });
    act(() => root.render(<PlanReviewDock />));
    await act(async () => {
      buttonByText("提出修改")!.click();
    });
    const submit = buttonByText("提交修改意见") as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    const textarea = container.querySelector("textarea")!;
    const setter = Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      "value",
    )!.set!;
    await act(async () => {
      setter.call(textarea, "第二步改成先做 C");
      textarea.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(submit.disabled).toBe(false);
    await act(async () => {
      textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(vi.mocked(ipc.respondPlanReview)).not.toHaveBeenCalled();
    await act(async () => {
      submit.click();
    });
    expect(vi.mocked(ipc.respondPlanReview)).toHaveBeenCalledWith(
      "p-1",
      1,
      "request_changes",
      "第二步改成先做 C",
    );
    expect(planRows()[0].planReview?.status).toBe("changes_requested");
  });
}

describe("PlanReviewDock actions", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    settledRuns.clear();
    runRouting.clear();
    void i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    seed(recordOf());
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    useChatStore.setState({ active: null, openTabs: [], bySession: {}, streamingByKey: {} });
  });

  approvalAndDeferral();
  feedbackAndReopening();

  it("a conflict outcome shows the supersession notice and refreshes the record", async () => {
    vi.mocked(ipc.respondPlanReview).mockResolvedValue({
      outcome: "conflict",
      review: recordOf({ status: "expired" }),
    });
    act(() => root.render(<PlanReviewDock />));
    await act(async () => {
      buttonByText("批准并执行")!.click();
    });
    expect(container.textContent).toContain("已被另一窗口或新版本取代");
    expect(planRows()[0].planReview?.status).toBe("expired");
    // The held panel is read-only: no decision affordance survives.
    expect(buttonByText("批准并执行")).toBeFalsy();
    expect(container.textContent).toContain("已失效");
  });

  it("an IPC error keeps the revision open and never fakes approval", async () => {
    vi.mocked(ipc.respondPlanReview).mockRejectedValue(new Error("管道已断开"));
    act(() => root.render(<PlanReviewDock />));
    await act(async () => {
      buttonByText("批准并执行")!.click();
    });
    expect(container.textContent).toContain("提交失败");
    const record = planRows()[0].planReview;
    expect(record?.status).toBe("awaiting_review");
    // The card is actionable again for a retry.
    expect((buttonByText("批准并执行") as HTMLButtonElement).disabled).toBe(false);
  });

  it("a double click submits once", async () => {
    let resolve: ((v: PlanRespondOutcome) => void) | undefined;
    vi.mocked(ipc.respondPlanReview).mockImplementation(
      () => new Promise<PlanRespondOutcome>((r) => { resolve = r; }),
    );
    act(() => root.render(<PlanReviewDock />));
    const approve = buttonByText("批准并执行") as HTMLButtonElement;
    await act(async () => {
      approve.click();
    });
    await act(async () => {
      (buttonByText("批准并执行") as HTMLButtonElement).click();
    });
    expect(vi.mocked(ipc.respondPlanReview)).toHaveBeenCalledTimes(1);
    expect(planRows()[0].planReview?.status).toBe("submitting");
    await act(async () => {
      resolve?.({ outcome: "applied", review: recordOf({ status: "approved" }) });
    });
    expect(planRows()[0].planReview?.status).toBe("approved");
  });
});

describe("PlanReviewCard timeline card & preview", () => {
  let container: HTMLDivElement;
  let root: Root;

  const buttonByText = (needle: string) =>
    [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes(needle),
    );

  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    void i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("renders accessible status text for every lifecycle state", () => {
    const cases: Array<[PlanReview["status"], string]> = [
      ["draft", "规划中"],
      ["awaiting_review", "待审批"],
      ["submitting", "提交中"],
      ["approved", "已批准"],
      ["changes_requested", "已请求修改"],
      ["deferred", "暂不执行"],
      ["cancelled", "已取消"],
      ["expired", "已失效"],
      ["superseded", "已被新版本取代"],
    ];
    for (const [status, text] of cases) {
      act(() => root.render(<PlanReviewCard message={planMessage(recordOf({ status }))} />));
      expect(container.textContent).toContain(text);
      expect(container.textContent).toContain("重构方案");
      expect(container.textContent).toContain("claude");
      expect(container.textContent).toContain("版本 1");
    }
  });

  it("a settled revision offers view and copy but no approval affordance", () => {
    act(() =>
      root.render(<PlanReviewCard message={planMessage(recordOf({ status: "approved" }))} />),
    );
    expect(buttonByText("查看完整计划")).toBeTruthy();
    expect(buttonByText("复制原文")).toBeTruthy();
    expect(container.textContent).not.toContain("批准并执行");
    expect(container.textContent).not.toContain("提出修改");
  });

  it("copy writes the raw markdown to the clipboard", async () => {
    const writeText = vi.fn(async () => {});
    Object.assign(navigator, { clipboard: { writeText } });
    act(() => root.render(<PlanReviewCard message={planMessage(recordOf())} />));
    await act(async () => {
      buttonByText("复制原文")!.click();
    });
    expect(writeText).toHaveBeenCalledWith(recordOf().content);
  });

  it("the full preview renders markdown; Esc and close never call the IPC", async () => {
    act(() => root.render(<PlanReviewCard message={planMessage(recordOf())} />));
    await act(async () => {
      buttonByText("查看完整计划")!.click();
    });
    // Native <dialog> carries the implicit dialog role; the test looks it up
    // by element because jsdom does not map the implicit ARIA role.
    const dialog = document.querySelector("dialog");
    expect(dialog).toBeTruthy();
    expect(dialog!.textContent).toContain("第一步做 A");
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.querySelector("dialog")).toBeNull();
    expect(vi.mocked(ipc.respondPlanReview)).not.toHaveBeenCalled();
    // Re-open and close via the button: still no IPC.
    await act(async () => {
      buttonByText("查看完整计划")!.click();
    });
    await act(async () => {
      (document.querySelector('[aria-label="关闭预览"]') as HTMLButtonElement).click();
    });
    expect(document.querySelector("dialog")).toBeNull();
    expect(vi.mocked(ipc.respondPlanReview)).not.toHaveBeenCalled();
  });
});
