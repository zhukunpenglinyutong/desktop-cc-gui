import { describe, expect, it } from "vitest";
import { filterEngineOptions, orderEngineOptions } from "./engine-options";
import type { EngineInfo } from "@/lib/ipc";

function engine(id: string, over: Partial<EngineInfo> = {}): EngineInfo {
  return { id, enabled: true, available: true, ...over } as EngineInfo;
}

const t = (key: string) => key;

describe("filterEngineOptions", () => {
  it("drops disabled engines entirely", () => {
    const out = filterEngineOptions(
      [engine("omp"), engine("claude", { enabled: false })],
      null,
      t,
    );
    expect(out.map((o) => o.id)).toEqual(["omp"]);
  });

  it("drops engines the local binary probe marks uninstalled", () => {
    const out = filterEngineOptions(
      [engine("omp", { available: false }), engine("claude")],
      null,
      t,
    );
    expect(out.map((o) => o.id)).toEqual(["claude"]);
  });

  it.each([
    ["found", true, true, undefined],
    ["searching", false, true, "chat.engineSearching"],
    ["failed", false, true, "chat.engineSearchFailed"],
    ["missing", false, false, undefined],
  ] as const)("lookup result %s decides whether the engine can be picked", (detection, available, listed, note) => {
    const [option] = filterEngineOptions([engine("claude", { available, detection })], null, t);
    expect(option !== undefined).toBe(listed);
    expect(option?.note).toBe(note);
    if (listed) expect(option).toMatchObject({ available, disabled: false });
  });

  it("a workspace that names its own engines says nothing about the local lookup", () => {
    const [option] = filterEngineOptions(
      [engine("omp", { available: false, detection: "searching" })],
      ["omp"],
      t,
    );
    expect(option).toMatchObject({ available: true });
    expect(option?.note).toBeUndefined();
  });

  it("WSL 工作区:只列发行版内探到的引擎,可用态按探针而非本机", () => {
    const out = filterEngineOptions(
      // 本机都没装(available=false),但发行版里探到 omp
      [engine("omp", { available: false }), engine("claude", { available: false })],
      ["omp"],
      t,
    );
    expect(out.map((o) => o.id)).toEqual(["omp"]);
    expect(out[0]?.available).toBe(true);
    expect(out[0]?.disabled).toBe(false);
  });
});

describe("orderEngineOptions", () => {
  const options = (ids: string[]) =>
    filterEngineOptions(ids.map((id) => engine(id)), null, t);

  it("follows the settings rail drag order, keyed cli:<id>", () => {
    const out = orderEngineOptions(options(["claude", "omp", "kimi"]), [
      "cli:kimi",
      "cli:claude",
    ]);
    expect(out.map((o) => o.id)).toEqual(["kimi", "claude", "omp"]);
  });

  it("keeps registry order when no preference is stored", () => {
    const out = orderEngineOptions(options(["omp", "claude"]), []);
    expect(out.map((o) => o.id)).toEqual(["omp", "claude"]);
  });
});
