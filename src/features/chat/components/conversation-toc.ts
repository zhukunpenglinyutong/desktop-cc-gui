import { stripAgentBlock } from "./agent-block";

export const MIN_CONVERSATION_TURNS = 3;

const INTERNAL_TAIL = /(?:^|\r?\n\r?\n)\[CCGUI internal (?:system|request)-tail\]\r?\n[\s\S]*$/;
const LEADING_CONTEXT = /^(?:# AGENTS\.md instructions(?: for [^\r\n]+)?\s*(?=<INSTRUCTIONS>))?<(INSTRUCTIONS|environment_context|agents-instructions|user_instructions|skill|recommended_plugins|system-reminder|user_info|ide_selection|opened_file|workspace_path|image_files)>/;
const USER_QUERY = /^<user_query>([\s\S]*)<\/user_query>$/;

/** Strip host-injected agent blocks and leading/trailing transcript envelopes
 *  while preserving multiline Markdown formatting inside the prompt. */
export function stripUserEnvelopes(text: string): { text: string; agentName?: string } {
  const stripped = stripAgentBlock(text);
  let body = stripped.text.replace(INTERNAL_TAIL, "").replace(/^(?:[ \t]*\r?\n)+/, "").replace(/[ \t\r\n]+$/, "");
  for (;;) {
    const source = body.trimStart();
    const context = LEADING_CONTEXT.exec(source);
    if (!context) break;
    const tag = context[1];
    const tokens = new RegExp("</?" + tag + ">", "g");
    let depth = 0;
    let end = 0;
    for (const token of source.matchAll(tokens)) {
      depth += token[0][1] === "/" ? -1 : 1;
      if (depth === 0) {
        end = token.index + token[0].length;
        break;
      }
    }
    if (!end) break;
    body = source.slice(end).replace(/^(?:[ \t]*\r?\n)+/, "");
  }
  return {
    text: USER_QUERY.exec(body)?.[1] ?? body,
    agentName: stripped.agentName,
  };
}

/** The one-line TOC preview. Only recognized transcript envelopes at the
 * edges are stripped so typed markup inside the prompt remains readable. */
export function conversationTurnSummary(text: string): string {
  return stripUserEnvelopes(text).text.replace(/\s+/g, " ").trim();
}
