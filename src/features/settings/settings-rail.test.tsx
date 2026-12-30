import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { useSettingsSearch } from "@/components/application/settings/settings-rail-search";
import i18n from "@/lib/i18n";

it("reindexes translated rows on resource changes, language changes and catalog replacement", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(document.createElement("div"));
  const groups = [{ id: "test", label: "", items: [{ key: "demo", label: "demo", icon: () => null }] }];
  const titles = { demo: "demo" };
  let search: ReturnType<typeof useSettingsSearch>;
  const entries = [{ page: "demo", anchor: "one", labelKey: "railtest:value" }];
  function Probe({ rows = entries }) {
    search = useSettingsSearch(groups, titles, rows);
    return null;
  }
  const label = () => search.resultGroups[0]?.hits[0]?.label;
  const language = i18n.language;
  try {
    i18n.addResourceBundle("zh", "railtest", { value: "find 中文" });
    i18n.addResourceBundle("en", "railtest", { value: "find English" });
    await i18n.changeLanguage("zh");
    act(() => root.render(<Probe />));
    act(() => search.setQuery("find"));
    expect(label()).toBe("find 中文");
    act(() => { i18n.addResource("zh", "railtest", "value", "find 更新"); });
    expect(label()).toBe("find 更新");
    await act(async () => { await i18n.changeLanguage("en"); });
    expect(label()).toBe("find English");
    act(() => { i18n.removeResourceBundle("en", "railtest"); });
    expect(label()).toBe("find 更新");
    act(() => root.render(<Probe rows={[]} />));
    expect(label()).toBeUndefined();
  } finally {
    act(() => root.unmount());
    for (const lng of ["zh", "en"]) i18n.removeResourceBundle(lng, "railtest");
    await i18n.changeLanguage(language);
  }
});
