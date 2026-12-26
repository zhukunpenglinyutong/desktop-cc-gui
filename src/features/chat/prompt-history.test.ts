import { beforeEach, describe, expect, it } from "vitest";
import { clearPromptHistory, deletePrompt, getPromptHistory, getPromptPasteRecovery, recordPrompt } from "./prompt-history";

describe("prompt history paste recovery", () => {
  beforeEach(() => {
    localStorage.clear();
    clearPromptHistory();
  });

  it("clears stale paste recovery when the same truncated prompt is submitted without attachments", () => {
    const mention = "@/tmp/pasted-texts/paste-1.txt";
    const submitted = `please summarize ${mention}${"x".repeat(400)}`;
    const recalled = submitted.trim().slice(0, 300);
    recordPrompt(submitted, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(recalled)).toBeDefined();

    recordPrompt(submitted);

    expect(getPromptPasteRecovery(recalled)).toBeUndefined();
  });

  it("clears stale paste recovery when re-submitted without that mention in attachments", () => {
    const mention = "@/tmp/pasted-texts/paste-2.txt";
    const prompt = `summarize ${mention}`;
    recordPrompt(prompt, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(prompt)).toBeDefined();

    recordPrompt(prompt, {});

    expect(getPromptPasteRecovery(prompt)).toBeUndefined();
  });

  it("never stores a dangling UTF-16 half at the recall boundary", () => {
    const prefix = "文".repeat(299);
    recordPrompt(prefix + "😀 end");
    expect(getPromptHistory().at(-1)).toBe(prefix);
  });

  it("clears paste recovery with prompt history", () => {
    const mention = "@/tmp/pasted-texts/paste-3.txt";
    const prompt = `summarize ${mention}`;
    recordPrompt(prompt, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(prompt)).toBeDefined();

    clearPromptHistory();

    expect(getPromptPasteRecovery(prompt)).toBeUndefined();
  });

  it("clears paste recovery when its prompt is evicted past the history cap", () => {
    const mention = "@/tmp/pasted-texts/paste-4.txt";
    const evicted = `prompt 0 ${mention}`;
    recordPrompt(evicted, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(evicted)).toBeDefined();
    for (let index = 1; index <= 200; index += 1) recordPrompt(`prompt ${index}`);

    expect(getPromptPasteRecovery(evicted)).toBeUndefined();
  });

  it("clears paste recovery when its prompt is deleted", () => {
    const mention = "@/tmp/pasted-texts/paste-5.txt";
    const prompt = `summarize ${mention}`;
    recordPrompt(prompt, { [mention]: { inserted: mention, original: "pasted contents" } });
    expect(getPromptPasteRecovery(prompt)).toBeDefined();

    deletePrompt(prompt);

    expect(getPromptPasteRecovery(prompt)).toBeUndefined();
  });

  it("recovers quoted and unquoted Windows backslash paste mention paths", () => {
    const quoted = String.raw`@"C:\tmp\pasted-texts\paste-6.txt"`;
    const unquoted = String.raw`@C:\tmp\pasted-texts\paste-7.txt`;
    const prompt = `summarize ${quoted} and ${unquoted}`;
    recordPrompt(prompt, {
      [quoted]: { inserted: quoted, original: "quoted contents" },
      [unquoted]: { inserted: unquoted, original: "unquoted contents" },
    });

    expect(getPromptPasteRecovery(prompt)).toEqual({
      [quoted]: { inserted: quoted, original: "quoted contents" },
      [unquoted]: { inserted: unquoted, original: "unquoted contents" },
    });
  });

  it("keeps entry A recovery when distinct entry B shares the same mention without attachments", () => {
    const mention = "@/tmp/pasted-texts/paste-shared.txt";
    const entryA = `first prompt ${mention}`;
    const entryB = `second prompt ${mention}`;
    recordPrompt(entryA, { [mention]: { inserted: mention, original: "shared original" } });
    recordPrompt(entryB);

    expect(getPromptPasteRecovery(entryA)).toEqual({
      [mention]: { inserted: mention, original: "shared original" },
    });
    expect(getPromptPasteRecovery(entryB)).toBeUndefined();
  });

  it("preserves a full paste mention that crosses the 300-character truncation boundary", () => {
    const mention = "@/tmp/pasted-texts/paste-boundary-1234567890.txt";
    const prefix = "a".repeat(290);
    const submitted = `${prefix} ${mention} trailing text`;
    recordPrompt(submitted, { [mention]: { inserted: mention, original: "boundary payload" } });

    const recalled = getPromptHistory().at(-1)!;
    expect(recalled).toContain(mention);
    expect(getPromptPasteRecovery(recalled)).toEqual({
      [mention]: { inserted: mention, original: "boundary payload" },
    });
  });
});
