/**
 * The agent-role block sendPrompt appends to an outgoing prompt when a
 * selected agent carries instructions. It is part of the committed history
 * (so the transcript the CLI sees matches ours), but the user bubble strips
 * it and shows a small badge instead.
 */
const AGENT_BLOCK_TITLE_LABEL = "Agent Role and Instructions";
const AGENT_BLOCK_HEADER = `## ${AGENT_BLOCK_TITLE_LABEL}`;
const AGENT_BLOCK_SINGLE_LINE_REGEX = /(?:^|\s)##\s*Agent Role and Instructions(?:\s|$)[\s\S]*$/;
const AGENT_BLOCK_TRUNCATED_HEADING_REGEX = /(?:^|\s)##\s+([^\r\n]+)$/;
const MIN_TRUNCATED_AGENT_PREFIX_LEN = "Agent".length;

/** Tail block: two blank-line separated `## Agent Role and Instructions`
 *  through end of text, or the same header opening the whole message. The
 *  `[\s\S]*$` body also matches a streaming half-block that has no end yet. */
const AGENT_BLOCK_TAIL_REGEX =
  /(?:\r?\n\r?\n|^)##\s*Agent Role and Instructions\s*(?:\r?\n)+([\s\S]*)$/;
const AGENT_NAME_LINE_REGEX = /^Agent Name:[ \t]*(.+)$/m;
const AGENT_ICON_LINE_REGEX = /^Agent Icon:[ \t]*(.*)$/m;
const BOT_ID_LINE_REGEX = /^Bot Id:[ \t]*(.*)$/m;

/** A generated block is framed with a unique matching identity and its exact
 * UTF-16 length. Only a complete frame at the end of the prompt is hidden;
 * quoted templates and any question following them remain ordinary user text. */
function appendedFrame(text: string): { start: number; block: string } | null {
  const end = /\n<!-- ccgui:agent-end:([0-9a-f-]{36}):(\d+) -->$/.exec(text);
  if (!end) return null;
  const length = Number(end[2]);
  let start = end.index - length;
  const prefix = `\n\n<!-- ccgui:agent-start:${end[1]} -->\n`;
  let prefixLength = prefix.length;
  if (start === -2 && text.startsWith(prefix.slice(2))) { start = 0; prefixLength -= 2; }
  if (start < 0 || !text.slice(start).startsWith(prefix.slice(prefix.length - prefixLength))) return null;
  const block = text.slice(start + prefixLength, end.index);
  if (!block.startsWith(AGENT_BLOCK_HEADER + "\n\nAgent Name: ")) return null;
  return { start, block };
}

/** True when a stored block already is a complete, valid agent frame. */
export function isFramedAgentBlock(block: string): boolean {
  return appendedFrame(block) !== null;
}

export function stripAppendedAgentBlock(text: string): string {
  const frame = appendedFrame(text);
  return frame ? text.slice(0, frame.start) : text;
}

export interface StrippedAgentBlock {
  /** Message text with the agent block removed (trimmed of trailing space). */
  text: string;
  agentName?: string;
  agentIcon?: string;
  /** Bot the block was built from — lets the badge render a generated avatar. */
  botId?: string;
}

/** True when the prompt already ends with an injected agent block, so a
 *  re-send of a committed user message (grant retry) never double-injects. */
export function hasAgentBlock(text: string): boolean {
  return appendedFrame(text) !== null || AGENT_BLOCK_TAIL_REGEX.test(text);
}

/** Build the block sendPrompt appends after the user's prompt. `body` is the
 *  assembled bot prompt (see features/bots/bot-prompt.ts). `botId` rides
 *  along so the transcript badge can resolve a generated avatar; it is part
 *  of the committed text, exactly like the name and icon lines. */
export function buildBotBlock(input: {
  name: string;
  icon?: string;
  botId?: string;
  body: string;
}): string {
  const idLine = input.botId ? `Bot Id: ${input.botId}\n\n` : "";
  const identity = crypto.randomUUID();
  const frame = `\n\n<!-- ccgui:agent-start:${identity} -->\n${AGENT_BLOCK_HEADER}\n\nAgent Name: ${input.name}\n\nAgent Icon: ${input.icon ?? ""}\n\n${idLine}${input.body}`.replace(/\r\n?/g, "\n");
  return `${frame}\n<!-- ccgui:agent-end:${identity}:${frame.length} -->`;
}

/** Upgrade a persisted pre-frame block when it is attached to a new turn. */
export function frameLegacyAgentBlock(block: string): string {
  const identity = crypto.randomUUID();
  const legacy = block.replace(/\r\n?/g, "\n").replace(/^\n+/, "");
  const frame = `\n\n<!-- ccgui:agent-start:${identity} -->\n${legacy}`;
  return `${frame}\n<!-- ccgui:agent-end:${identity}:${frame.length} -->`;
}

/** Strip a flattened or character-truncated `## Agent Role and Instructions`
 *  marker that scanners may capture when deriving a one-line session title. */
export function stripAgentBlockTitle(title: string): string {
  // The history scanner folds whitespace and may cut through a host frame.
  title = title.replace(/\s*<!-- ccgui:agent-start:[\da-f-]+(?: -->.*)?$/i, "");

  const withoutFull = title.replace(AGENT_BLOCK_SINGLE_LINE_REGEX, "");
  const match = AGENT_BLOCK_TRUNCATED_HEADING_REGEX.exec(withoutFull);
  if (!match || match.index < 0) return withoutFull;
  const fragment = match[1].replace(/(?:\.\.\.|…)?\s*$/, "");
  if (
    fragment.length >= MIN_TRUNCATED_AGENT_PREFIX_LEN &&
    AGENT_BLOCK_TITLE_LABEL.startsWith(fragment)
  ) {
    return withoutFull.slice(0, match.index).replace(/\s+$/, "");
  }
  return withoutFull;
}

export function stripAgentBlock(text: string): StrippedAgentBlock {
  const frame = appendedFrame(text);
  const match = AGENT_BLOCK_TAIL_REGEX.exec(frame ? frame.block : text);
  if (!match || match.index < 0) return { text };
  const block = match[1] ?? "";
  const name = AGENT_NAME_LINE_REGEX.exec(block)?.[1]?.trim();
  const icon = AGENT_ICON_LINE_REGEX.exec(block)?.[1]?.trim();
  const botId = BOT_ID_LINE_REGEX.exec(block)?.[1]?.trim();
  return {
    // A message that opens with the block and has nothing before it
    // displays an empty body; the badge still carries the agent identity.
    text: text.slice(0, frame ? frame.start : match.index).replace(/\s+$/, ""),
    agentName: name || undefined,
    agentIcon: icon || undefined,
    botId: botId || undefined,
  };
}
