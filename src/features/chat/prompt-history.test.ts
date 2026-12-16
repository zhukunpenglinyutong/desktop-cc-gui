import { beforeEach, describe, expect, it } from "vitest";
import { clearPromptHistory, deletePrompt, getPromptPasteRecovery, recordPrompt } from "./prompt-history";

describe("prompt history paste recovery", () => {
  beforeEach(() => {
    localStorage.clear();
    clearPromptHistory();
  });

  it("clears stale paste recovery when the same truncated prompt is submitted without attachments", () => {
    const mention = "[paste]";
    const submitted = `please summarize ${mention}${"x".repeat(400)}`;
    const recalled = submitted.trim().slice(0, 300);
    recordPrompt(submitted, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(recalled)).toBeDefined();

    recordPrompt(submitted);

    expect(getPromptPasteRecovery(recalled)).toBeUndefined();
  });

  it("clears paste recovery with prompt history", () => {
    const prompt = "summarize [pasted text 1]";
    recordPrompt(prompt, { "[pasted text 1]": { inserted: "[pasted text 1]", original: "pasted contents" } });

    clearPromptHistory();

    expect(getPromptPasteRecovery(prompt)).toBeUndefined();
  });

  it("clears paste recovery when its prompt is evicted past the history cap", () => {
    const evicted = "prompt 0 [paste]";
    recordPrompt(evicted, { "[paste]": { inserted: "[paste]", original: "pasted contents" } });
    for (let index = 1; index <= 200; index += 1) recordPrompt(`prompt ${index}`);

    expect(getPromptPasteRecovery(evicted)).toBeUndefined();
  });

  it("clears paste recovery when its prompt is deleted", () => {
    const prompt = "summarize [pasted text 1]";
    recordPrompt(prompt, { "[pasted text 1]": { inserted: "[pasted text 1]", original: "pasted contents" } });

    deletePrompt(prompt);

    expect(getPromptPasteRecovery(prompt)).toBeUndefined();
  });
});
