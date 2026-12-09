import { stripAgentBlock } from "./agent-block";

export const MIN_CONVERSATION_TURNS = 3;

const INTERNAL_TAIL = /(?:^|\r?\n\r?\n)\[CCGUI internal (?:system|request)-tail\]\r?\n[\s\S]*$/;
const LEADING_CONTEXT = /^(?:# AGENTS\.md instructions(?: for [^\r\n]+)?\s*(?=<INSTRUCTIONS>))?<(INSTRUCTIONS|environment_context|agents-instructions|user_instructions|skill|recommended_plugins|system-reminder|user_info|ide_selection|opened_file|workspace_path|image_files)>[\s\S]*?<\/\1>\s*/;
const USER_QUERY = /^<user_query>([\s\S]*)<\/user_query>$/;

/** The one-line TOC preview. Only recognized transcript envelopes at the
 * edges are stripped so typed markup inside the prompt remains readable. */
export function conversationTurnSummary(text: string): string {
  let body = stripAgentBlock(text).text.replace(INTERNAL_TAIL, "").trim();
  let context = LEADING_CONTEXT.exec(body);
  while (context) {
    body = body.slice(context[0].length);
    context = LEADING_CONTEXT.exec(body);
  }
  return (USER_QUERY.exec(body)?.[1] ?? body).replace(/\s+/g, " ").trim();
}
