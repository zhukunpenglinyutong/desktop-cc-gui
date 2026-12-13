// Run with the readme-illustrations skill. Follow the steps in this directory's README.
export const url = "about:blank";
export const viewport = { width: 1280, height: 800 };
const origin = "http://127.0.0.1:51467";

export const shots = ["zh", "en"].flatMap(lang =>
  ["engines", "review", "plugins", "permissions"].map(view => ({
    name: view + "-" + lang,
    async prepare(page) {
      page.setDefaultTimeout(12000);
      await page.route("**/*", route => new URL(route.request().url()).origin === origin
        ? route.continue() : route.abort());
      await page.goto(origin + "/docs/illustrations/_preview.html?lang=" + lang + "&view=" + view);
      if (view === "engines") {
        await page.getByRole("button", { name: /^Claude Code \// }).click();
        await page.getByText("Haiku", { exact: true }).waitFor();
      } else if (view === "review") {
        await page.locator("main > div:first-child button[aria-expanded=false]").first().click();
        await page.locator('[data-process-item-index="3"] + div button').first().click();
        await page.getByText("pnpm test search", { exact: true }).waitFor();
      } else {
        await page.getByText("React Doctor", { exact: true }).click({ trial: view === "plugins" });
        if (view === "permissions") await page.locator("aside button[aria-expanded=false]").click();
        await page.evaluate(() => Promise.all([...document.images].map(img => img.decode())));
      }
      await page.evaluate(() => document.fonts.ready);
    },
  }))
);
