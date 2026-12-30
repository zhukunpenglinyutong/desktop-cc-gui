import { beforeEach, describe, expect, it, vi } from "vitest";
import { clearPromptHistory, deletePrompt, extractPasteMentions, getPromptHistory, getPromptPasteRecovery, recordPrompt } from "./prompt-history";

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
    expect(extractPasteMentions(evicted)).toEqual([mention]);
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

  it("does not classify ordinary pasted-text-like paths without an issued reference", () => {
    const ordinary = "review @/work/project/pasted-texts/paste-notes.txt";
    const uuidLooking = "review @/work/project/pasted-texts/paste-00000000-0000-0000-0000-000000000001.txt";
    clearPromptHistory();
    expect(extractPasteMentions(ordinary)).toEqual([]);
    expect(extractPasteMentions(uuidLooking)).toEqual([]);
    recordPrompt(ordinary);
    expect(getPromptPasteRecovery(ordinary)).toBeUndefined();
  });

  it("classifies only the exact issued reference, including quoted Windows spelling", () => {
    const quoted = String.raw`@"C:\tmp\pasted-texts\paste-issued-exact.txt"`;
    const attachment = { inserted: quoted + " ", original: "issued" };
    clearPromptHistory();
    recordPrompt(`read ${quoted}`, { [quoted]: attachment });
    expect(extractPasteMentions(`read ${quoted}`)).toEqual([quoted]);
    expect(getPromptPasteRecovery(`read ${quoted}`)).toEqual({ [quoted]: attachment });
    expect(getPromptPasteRecovery(`read ${quoted} later`)).toBeUndefined();
  });

  it("requires the whole issued path and returns just the spelling in the prompt", () => {
    const file = "paste-e72d8f7e-031f-4304-bdaf-30673600be14.txt";
    const mention = "@C:/Data/pasted-texts/" + file;
    recordPrompt(mention, { [mention]: { inserted: mention, original: "clipboard" } });
    deletePrompt(mention);
    const backslashes = mention.replaceAll("/", "\\");
    const quoted = '@"' + backslashes.slice(1) + '"';
    for (const token of [mention, backslashes, quoted]) {
      expect(extractPasteMentions("Read " + token)).toEqual([token]);
    }
    for (const ordinary of [mention + ".bak", mention + "/child", "@/project/pasted-texts/" + file, "@C:/Data/" + file]) {
      expect(extractPasteMentions(ordinary)).toEqual([]);
    }
    expect(getPromptPasteRecovery(mention)).toBeUndefined();
  });

  it("remembers an issued identity after reload without persisting its clipboard bytes", async () => {
    const mention = '@"C:/Data Dir/pasted-texts/paste-d32a6328-b232-4416-b475-b8557d874c4b.txt"';
    const original = "private clipboard text 😀";
    recordPrompt(mention, { [mention]: { inserted: mention + " ", original } });
    deletePrompt(mention);
    expect(JSON.stringify(localStorage)).not.toContain(original);
    vi.resetModules();
    const reloaded = await import("./prompt-history");
    expect(reloaded.getPromptPasteRecovery(mention)).toBeUndefined();
    expect(reloaded.extractPasteMentions(mention)).toEqual([mention]);
    expect(reloaded.extractPasteMentions(mention.replace("Data Dir", "Project"))).toEqual([]);
  });
});
