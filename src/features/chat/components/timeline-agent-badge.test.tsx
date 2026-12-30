import "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Message } from "@/lib/ipc";
import { MessageRow } from "./TimelineMessage";
import { buildBotBlock } from "./agent-block";

const copy = vi.hoisted(() => vi.fn());
vi.mock("@/hooks/use-copied", () => ({ useCopied: () => ({ copied: false, copy }) }));
vi.mock("@/features/bots/bot-avatar", () => ({
  BotAvatarView: ({ avatar, seed }: { avatar: { value?: string }; seed: string }) =>
    <span data-avatar-seed={seed}>{avatar.value}</span>,
}));

describe("timeline agent badge", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    copy.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  function message(overrides: Partial<Message> = {}): Message {
    return {
      seq: 1,
      role: "user",
      text: `Question${buildBotBlock({ name: "Live name", icon: "🔍", botId: "original", body: "private instructions" })}`,
      ts: null,
      ...overrides,
    };
  }

  it("prefers a verified reloaded badge and never renders its private block", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={message({
            agentBadge: { name: "Reloaded name", icon: "🧪", botId: "deleted-bot" },
          })}
          workspacePath="/ws"
          turnFinal
        />,
      );
    });

    expect(container.textContent).toContain("Reloaded name");
    expect(container.textContent).not.toContain("Live name");
    expect(container.innerHTML).not.toContain("private instructions");
    expect(container.querySelectorAll("[data-avatar-seed]")).toHaveLength(1);
    expect(container.querySelector('[data-avatar-seed="deleted-bot"]')?.textContent).toBe("🧪");
    expect(container.textContent).toContain("Question");
    await act(async () => container.querySelector<HTMLButtonElement>(".message-copy-btn")!.click());
    expect(copy).toHaveBeenCalledExactlyOnceWith("Question");
  });

  it.each(["live", "reopened", "forked", "legacy"])("shows one identity per duplicate Question in %s rows", async source => {
    const badge = { name: "Live name", icon: "🔍", botId: "original" };
    const rows = [1, 3].map(seq => {
      if (source === "live") return message({ seq, hostAppendedBot: true, forkText: "Question" });
      if (source === "legacy") return message({ seq });
      const saved = message({ seq, text: "Question", agentBadge: badge });
      return source === "forked" ? structuredClone(saved) : saved;
    });
    await act(async () => {
      root.render(<>{rows.map(row =>
        <MessageRow key={row.seq} message={row} workspacePath="/ws" turnFinal />,
      )}</>);
    });
    expect(container.textContent?.match(/Live name/g)).toHaveLength(2);
    expect(container.textContent?.match(/Question/g)).toHaveLength(2);
    const avatars = container.querySelectorAll("[data-avatar-seed]");
    expect([...avatars].map(node => [node.getAttribute("data-avatar-seed"), node.textContent]))
      .toEqual([["original", "🔍"], ["original", "🔍"]]);
    expect(container.innerHTML).not.toMatch(/private instructions|ccgui:agent/);
    await act(async () => container.querySelectorAll<HTMLButtonElement>(".message-copy-btn").forEach(button => button.click()));
    expect(copy.mock.calls).toEqual([["Question"], ["Question"]]);
  });

  it("does not borrow missing verified fields from a live frame", async () => {
    await act(async () => {
      root.render(<MessageRow message={message({ agentBadge: { name: "Recorded" } })} workspacePath="/ws" turnFinal />);
    });
    expect(container.querySelector("[data-avatar-seed]")?.getAttribute("data-avatar-seed")).toBe("Recorded");
    expect(container.innerHTML).not.toMatch(/original|🔍|private instructions/);
  });

  it("keeps the legacy live fallback and quoted bot templates as user text", async () => {
    const quoted = "Here is a template:\n```md\n\n## Agent Role and Instructions\n\nAgent Name: Example\n```\n\nQuestion";
    await act(async () => {
      root.render(
        <>
          <MessageRow message={message()} workspacePath="/ws" turnFinal />
          <MessageRow
            message={{ seq: 2, role: "user", text: quoted, ts: null }}
            workspacePath="/ws"
            turnFinal
          />
        </>,
      );
    });

    expect(container.textContent).toContain("Live name");
    expect(container.textContent).toContain("Agent Name: Example");
    expect(container.textContent).toContain("Question");
    expect(container.querySelectorAll("[data-avatar-seed]")).toHaveLength(1);
    await act(async () => container.querySelectorAll<HTMLButtonElement>(".message-copy-btn")[1].click());
    expect(copy).toHaveBeenCalledExactlyOnceWith(quoted);
  });
});
