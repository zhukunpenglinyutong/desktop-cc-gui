import { describe, expect, it } from "vitest";
import { buildPrReviewDemoFlow } from "../builtin/pr-review";
import { parseMissionFlowDefinition } from "./protocol";
import { hasBlockingIssues, validateMissionFlow } from "./validator";

describe("mission protocol and validation", () => {
  it.each(["input", "tool", "agent", "human", "output", "foreach"])("rejects invalid %s configuration", (type) => {
    const normalized = parseMissionFlowDefinition({
      nodes: [{ id: "invalid", title: "invalid", type, [type]: {} }],
    });
    expect(normalized.issueCodes).toEqual(["missingConfig", "emptyFlow"]);
    expect(normalized.value?.nodes).toEqual([]);
  });

  it("decodes nested loops for rejection by validation in diagnostic order", () => {
    const flow = buildPrReviewDemoFlow();
    const nested = structuredClone(flow.nodes[1]);
    flow.nodes[1].foreach!.body.nodes.push(nested);
    flow.settings.concurrency = 20;
    const parsed = parseMissionFlowDefinition(flow);
    expect(parsed.issueCodes).toEqual([]);
    expect(parsed.value?.nodes[1].foreach?.body.nodes.at(-1)?.type).toBe("foreach");
    const issues = validateMissionFlow(parsed.value!);
    expect(issues.map((issue) => issue.code)).toEqual(["concurrencyRange", "nestedForeach", "simulatedOnly"]);
    expect(hasBlockingIssues(issues)).toBe(true);
  });

  it("treats a node without outgoing edges as terminal, even if it is not an output", () => {
    const flow = buildPrReviewDemoFlow();
    flow.nodes.push({ ...flow.nodes[0], id: "extra" });
    const issues = validateMissionFlow(flow);
    expect(issues.map((issue) => issue.code)).toEqual(["simulatedOnly"]);
    expect(hasBlockingIssues(issues)).toBe(false);
  });

  it("reports an unreachable cycle separately from the non-blocking reachability warning", () => {
    const flow = buildPrReviewDemoFlow();
    flow.nodes.push({ ...flow.nodes[0], id: "extra" });
    flow.edges.push({ id: "loop", from: "extra", to: "extra" });
    const issues = validateMissionFlow(flow);
    expect(issues.map((issue) => issue.code)).toEqual([
      "selfLoop", "cycle", "danglingBranch", "simulatedOnly",
    ]);
    const warning = issues.find((issue) => issue.code === "danglingBranch")!;
    expect(warning).toMatchObject({ severity: "warning", nodeId: "extra" });
    expect(hasBlockingIssues([warning])).toBe(false);
    expect(hasBlockingIssues(issues)).toBe(true);
  });
});
