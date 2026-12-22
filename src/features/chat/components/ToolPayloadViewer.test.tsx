import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { ToolPayloadViewer } from "./ToolPayloadViewer";

// MessageImages pulls in @/lib/i18n, which also needs initReactI18next.
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
  initReactI18next: { type: "3rdParty", init: () => {} },
}));

describe("ToolPayloadViewer edit outcomes", () => {
  const args = { path: "notes.md", old_string: "old", new_string: "new" };

  it("shows an unsuccessful edit's diagnostic instead of a successful diff", () => {
    const html = renderToStaticMarkup(
      <ToolPayloadViewer toolName="Edit" args={args} result={{ stdout: "started", text: "disk full", isError: true }} />,
    );
    expect(html).toContain("chat.toolCallArgs");
    expect(html).toContain("chat.toolResult");
    expect(html).toContain("disk full");
  });

  it("continues showing the diff for successful edits", () => {
    const html = renderToStaticMarkup(
      <ToolPayloadViewer toolName="Edit" args={args} result={{ isError: false }} />,
    );
    expect(html).not.toContain("chat.toolCallArgs");
    expect(html).toContain("old");
    expect(html).toContain("new");
  });
});
