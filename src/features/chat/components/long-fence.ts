/** Only accept a leading, unindented fence with a simple language name.
 * Other syntax (including math, indentation and escapes in the info string)
 * needs the regular Markdown pipeline. Always check the first closing line:
 * a subsequent packet can extend a tentative closing marker into code. */
export function readLongFence(text: string) {
  const opening = /^(```|~~~)([\w+-]+)[ \t]*\n/.exec(text);
  if (!opening || opening[2] === "math") return;
  const end = opening[1] === "```" ? /\n {0,3}`{3,}[ \t]*(?=\n|$)/ : /\n {0,3}~{3,}[ \t]*(?=\n|$)/;
  const close = end.exec(text);
  const after = close ? close.index + close[0].length : text.length;
  if (/[\r\0\uE000]/.test(text.slice(0, after))) return;
  const body = text.slice(opening[0].length, close ? close.index + 1 : undefined);
  // mdast removes one terminal line break. Its HAST code handler adds one
  // back for non-empty values. Leave the empty case to the parser.
  if (!body || body === "\n") return;
  return {
    language: opening[2],
    value: body.endsWith("\n") ? body : body + "\n",
    closed: !!close,
    // A following block can start immediately after the closing line.
    // Give the entire suffix to the regular parser, including references.
    tail: text.slice(after),
  };
}
