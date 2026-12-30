import { afterEach, expect, it } from "vitest";
import type { BeforeTurnEvent, PromptContribution } from "@ccgui/plugin-sdk";
import { collectBeforeTurnContributions, confirmPromptContributions, registerTurnHooks } from "@/features/plugins/runtime/hooks";
import {
  migrateSessionContributions,
  prepareSessionContributions,
  sessionContributionScope,
  type SessionContributions,
} from "./session-contributions";

const cleanup: Array<() => void> = [];
const native = sessionContributionScope("claude", "session", "/workspace");
const draft = sessionContributionScope("claude", null, "/workspace");
const collect = async () =>
  (await collectBeforeTurnContributions({ turnId: "turn" } as BeforeTurnEvent)).promptContributions;

function register(owner: string, ids: string[]) {
  const promptContributions: PromptContribution[] = ids.map(id => ({
    id, content: id, placement: "system-tail", visibility: "internal", persistence: "session",
  }));
  const dispose = registerTurnHooks(owner, { beforeTurn: () => ({ promptContributions }) });
  cleanup.push(dispose);
  return dispose;
}

afterEach(() => {
  while (cleanup.length) cleanup.pop()?.();
});

it("retries a restored session's withdrawal until acceptance without rewriting the scope", () => {
  const first = prepareSessionContributions({}, native, [], true);
  const retry = prepareSessionContributions(first.next!, native, [], true);
  expect(first.promptContributions).toHaveLength(1);
  expect(retry.promptContributions[0]).toBe(first.promptContributions[0]);
  expect(retry.next).toBeNull();
  confirmPromptContributions(retry.promptContributions);
  expect(prepareSessionContributions(first.next!, native, [], true)).toEqual({
    promptContributions: [], next: null,
  });
});

it("withdraws only a retired owner before the remaining active instructions", async () => {
  const retire = register("old", ["old-command"]);
  register("current", ["current-command"]);
  const first = prepareSessionContributions({}, draft, await collect(), false);
  const retained = first.next![draft].remembered["current-command"];
  retire();
  const retired = prepareSessionContributions(first.next!, draft, [], false);
  expect(retired.promptContributions[0]).toBe(first.next![draft].resets.old);
  expect(retired.promptContributions[1]).toBe(retained);
  expect(first.next![draft].remembered["old-command"]).toBeDefined();
  confirmPromptContributions(retired.promptContributions);
  const next = prepareSessionContributions(retired.next!, draft, [], false);
  expect(next.promptContributions).toEqual([retained]);
  expect(next.next).toBeNull();
});

it("bounds a merged pending/native scope without mutating the accepted snapshot", async () => {
  const ids = Array.from({ length: 40 }, (_, i) => "rule-" + i);
  register("plugin", ids);
  const contributions = await collect();
  const first = prepareSessionContributions({}, native, contributions.slice(0, 20), false);
  const second = prepareSessionContributions(first.next!, draft, contributions.slice(20), false);
  const merged = migrateSessionContributions(second.next!, "claude", "/workspace", "session")!;
  expect(Object.keys(merged[native].remembered)).toEqual(ids);
  Object.freeze(merged[native].remembered);
  const bounded = prepareSessionContributions(merged, native, [], false);
  expect(Object.keys(merged[native].remembered)).toEqual(ids);
  expect(Object.keys(bounded.next![native].remembered)).toEqual(ids.slice(-32));
  expect(bounded.promptContributions.map(item => item.id)).toEqual(ids.slice(-32));
});

it("falls back to a generic reset after active owner eviction and bounds the scope count", async () => {
  for (let i = 0; i < 34; i++) register("owner-" + i, ["rule-" + i]);
  const first = prepareSessionContributions({}, draft, await collect(), false);
  expect(first.next![draft].overflowed).toBe(true);
  expect(Object.keys(first.next![draft].resets)).toHaveLength(32);
  const next = prepareSessionContributions(first.next!, draft, [], false);
  // Retained owners 2..33 precede 0..1 in the original merged turn. The
  // two expired owners are withdrawn before the generic overflow notice.
  expect(next.promptContributions.slice(0, 3).map(item => item.id)).toEqual([
    "host:internal-instructions-reset:owner-0",
    "host:internal-instructions-reset:owner-1",
    "host:internal-instructions-reset:",
  ]);
  expect(next.promptContributions[2]).toBe(next.next![draft].resets[""]);
  let all: SessionContributions = next.next!;
  for (let i = 0; i < 64; i++) {
    all = prepareSessionContributions(all, "scope-" + i, [], false).next!;
  }
  expect(Object.keys(all)).toHaveLength(64);
  expect(all[draft]).toBeUndefined();
});
