import { createInstance } from "i18next";
import { expect, it, vi } from "vitest";
import { messages } from "./catalog";
import { en } from "./en";
import { ko } from "./ko";
import { zh } from "./zh";

it("materializes each resource group once, including when i18next reads fallback keys", async () => {
  const choose = vi.fn((chinese: string) => chinese);
  const resource = messages(choose);
  expect(choose).not.toHaveBeenCalled();
  expect(Object.keys(resource)).toEqual(Object.keys(zh));
  expect(choose).not.toHaveBeenCalled();

  const instance = createInstance();
  await instance.init({ resources: { zh: { translation: resource } }, lng: "en", fallbackLng: "zh" });
  expect(instance.t("crash.title")).toBe(zh.crash.title);
  const calls = choose.mock.calls.length;
  expect(calls).toBeGreaterThan(0);
  expect(instance.t("crash.quit")).toBe(zh.crash.quit);
  expect(choose).toHaveBeenCalledTimes(calls);
  expect(Object.getOwnPropertyDescriptor(resource, "settings")?.get).toBeDefined();
  resource.settings = en.settings;
  expect(instance.t("settings.title")).toBe(en.settings.title);
  expect(resource.settings).toBe(en.settings);
});

it("keeps locale arrays and objects independent across reads and writes", () => {
  const copy = messages((_zh, english) => english);
  expect(copy.plugins.market.aiSteps).toEqual(en.plugins.market.aiSteps);
  copy.plugins.market.aiSteps.pop();
  expect(copy.plugins.market.aiSteps).toHaveLength(en.plugins.market.aiSteps.length - 1);
  expect(ko.plugins.market.aiSteps).not.toBe(en.plugins.market.aiSteps);
  expect(zh.plugins.market.aiSteps).not.toBe(ko.plugins.market.aiSteps);
});
