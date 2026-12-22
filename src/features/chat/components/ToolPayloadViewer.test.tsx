import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { ToolPayloadViewer } from "./ToolPayloadViewer";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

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
