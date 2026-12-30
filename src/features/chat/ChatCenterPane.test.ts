import { describe, expect, it } from "vitest";
import { centerSurfaces } from "./ChatCenterPane";

/** Base input with every surface inactive; each test flips only what it
 *  needs, so a future new surface doesn't silently break every case here. */
const BASE = {
  activeFilePath: null,
  activeBrowserId: null,
  activePluginTabId: null,
  pluginHubActive: false,
  missionActive: false,
  notesActive: false,
  subagentsActive: false,
  diffOpen: false,
} as const;

describe("centerSurfaces priority", () => {
  it("子智能体工作台优先于版本更新说明在视（与 use-chat-tabs 的 activeCenterTabKey 对齐，issue 3 回归）", () => {
    // 维护者反馈：版本更新说明自动弹出时，若用户正打开着子智能体工作台，
    // 画面会被更新说明抢过去，但页签高亮却落在子智能体自己的页签上——
    // 两套优先级顺序没对齐。
    const surfaces = centerSurfaces({ ...BASE, subagentsActive: true, notesActive: true });
    expect(surfaces.subagents).toBe(true);
    expect(surfaces.notes).toBe(false);
  });

  it("任务工作台仍优先于子智能体工作台", () => {
    const surfaces = centerSurfaces({ ...BASE, subagentsActive: true, missionActive: true });
    expect(surfaces.mission).toBe(true);
    expect(surfaces.subagents).toBe(false);
  });

  it("插件中心仍优先于子智能体工作台", () => {
    const surfaces = centerSurfaces({ ...BASE, subagentsActive: true, pluginHubActive: true });
    expect(surfaces.hub).toBe(true);
    expect(surfaces.subagents).toBe(false);
  });

  it("单独打开子智能体工作台时在视，聊天面让位", () => {
    const surfaces = centerSurfaces({ ...BASE, subagentsActive: true });
    expect(surfaces.subagents).toBe(true);
    expect(surfaces.chat).toBe(false);
  });
});
