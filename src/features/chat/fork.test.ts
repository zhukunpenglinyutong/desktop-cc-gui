import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { FORK_ENGINES, engineSupportsFork, forkUnavailableReason } from "./fork";

const here = dirname(fileURLToPath(import.meta.url));

function extractRegisteredForkEngines(modSrc: string, dshSrc: string): string[] {
  const tableMatch = modSrc.match(
    /const FORK_SUPPORT:\s*&\[ForkSupport\]\s*=\s*&\[([\s\S]*?)\];/,
  );
  if (!tableMatch) {
    throw new Error("FORK_SUPPORT table must exist in fork/mod.rs");
  }
  const registeredSymbols = tableMatch[1]
    .split(",")
    .map((entry) => entry.replace(/\/\/.*$/gm, "").trim())
    .filter(Boolean)
    .map((entry) => entry.split("::").pop()!);
  const combined = `${modSrc}\n${dshSrc}`;
  return registeredSymbols.map((symbol) => {
    const defMatch = combined.match(
      new RegExp(
        `const\\s+${symbol}\\s*:[\\s\\S]*?=\\s*(?:super::fork::)?ForkSupport\\s*\\{[\\s\\S]*?engine:\\s*"([a-z]+)",`,
      ),
    );
    if (!defMatch) {
      throw new Error(`missing ForkSupport definition for ${symbol}`);
    }
    return defMatch[1];
  });
}

/** 分叉入口的可用性判定：引擎白名单必须与后端 `fork_session` 的允许集合一致，
 *  原因按"用户最该先知道的那一件事"取。 */
describe("fork availability", () => {
  const base = { engine: "claude", remote: false, live: false, pending: false };

  it("is available for every engine the backend can fork, at rest", () => {
    // 逐引擎列出来而不是只挑两个：漏掉任何一个，那个引擎的分叉入口会永远置灰，
    // 而其余测试**照样全绿**（行为测试只覆盖被列出的引擎）。
    for (const engine of ["claude", "codex", "dsh", "pi"]) {
      expect(engineSupportsFork(engine), engine).toBe(true);
      expect(forkUnavailableReason({ ...base, engine }), engine).toBeNull();
    }
  });

  it("keeps FORK_ENGINES in step with the backend capability table", () => {
    // 权威在后端 `FORK_SUPPORT` 数组里的**实际注册项**，而不是文件里随便出现过
    // 的结构体字面量：如果有人从 `FORK_SUPPORT` 数组里删掉了 `PI_FORK` 却留着
    // `const PI_FORK` 声明，旧的全局正则仍会通过，这里直接解析数组元素再反查
    // 各自对应的 `const <NAME>: ... = ... { engine: "<id>", ... }` 定义。
    const modSrc = readFileSync(
      resolve(here, "../../../src-tauri/src/engine/fork/mod.rs"),
      "utf8",
    );
    const dshSrc = readFileSync(
      resolve(here, "../../../src-tauri/src/engine/fork_dsh.rs"),
      "utf8",
    );
    const registeredEngines = extractRegisteredForkEngines(modSrc, dshSrc);
    expect(registeredEngines.length).toBeGreaterThanOrEqual(4);
    expect([...new Set(registeredEngines)].sort()).toEqual([...FORK_ENGINES].sort());

    // 反证：只从 `FORK_SUPPORT` 数组中删掉 `PI_FORK`（保留 `const PI_FORK` 声明），
    // 解析结果必须不再包含 `"pi"`，避免同步测试漏报。
    const withoutPiRegistration = modSrc.replace(/\bPI_FORK\s*,?/, "");
    expect(extractRegisteredForkEngines(withoutPiRegistration, dshSrc)).not.toContain(
      "pi",
    );
  });

  it("reports remote ahead of everything else", () => {
    // 远程会话即使引擎在白名单里也只能说远程：没有本地转录本可写，说"引擎
    // 不支持"会把用户引到错的方向。
    expect(forkUnavailableReason({ ...base, remote: true })).toBe("remote");
    expect(
      forkUnavailableReason({
        engine: "kimi",
        remote: true,
        live: true,
        pending: true,
      }),
    ).toBe("remote");
  });

  it("reports an engine outside the backend allow-list", () => {
    expect(forkUnavailableReason({ ...base, engine: "kimi" })).toBe("engine");
    expect(forkUnavailableReason({ ...base, engine: "" })).toBe("engine");
  });

  it("reports an image-only turn, after the session-level blockers", () => {
    // 纯图片轮：定位得到但没有文本摘要可当锚点。它比"这一轮还在跑"更持久、也更
    // 贴近用户刚点的那条消息，所以排在会话级阻塞之后、进行态之前。
    expect(forkUnavailableReason({ ...base, imageOnly: true })).toBe("image-only");
    expect(forkUnavailableReason({ ...base, imageOnly: true, live: true })).toBe(
      "image-only",
    );
    expect(forkUnavailableReason({ ...base, imageOnly: true, pending: true })).toBe(
      "image-only",
    );
    // 会话级阻塞仍然优先：远程 / 引擎不支持时，说"这一轮只有图片"会把方向引错。
    expect(forkUnavailableReason({ ...base, imageOnly: true, remote: true })).toBe(
      "remote",
    );
    expect(
      forkUnavailableReason({ ...base, imageOnly: true, engine: "kimi" }),
    ).toBe("engine");
    // 有文本就不该落到这个原因上。
    expect(forkUnavailableReason({ ...base, imageOnly: false })).toBeNull();
  });

  it("reports an in-flight fork as busy, ahead of a live turn", () => {
    expect(forkUnavailableReason({ ...base, pending: true })).toBe("busy");
    expect(forkUnavailableReason({ ...base, pending: true, live: true })).toBe(
      "busy",
    );
    expect(forkUnavailableReason({ ...base, live: true })).toBe("live");
  });
});