/** Only committed picker decisions live here. The tab owns corrections that
 * must outlive a pane (including sends from its background queue). */
export type ModelDecision = Readonly<{
  key: string;
  workspacePath: string;
  engine: string;
  provider: string | null;
  input: string | undefined;
  output: string | undefined;
  revision: number;
}>;

// Native session keys omit the workspace. Split panes can temporarily share
// one session, so a late render or cleanup must not replace the newer decision.
const decisions = new Map<string, ModelDecision>();
const scope = (key: string, workspacePath: string, engine: string) =>
  JSON.stringify([key, workspacePath, engine]);

export function publishModelDecision(value: ModelDecision): () => void {
  const id = scope(value.key, value.workspacePath, value.engine);
  const current = decisions.get(id);
  if (current && current.revision >= value.revision) return () => {};
  decisions.set(id, value);
  return () => {
    if (decisions.get(id) === value) decisions.delete(id);
  };
}

export function effectiveModel(
  key: string, workspacePath: string, engine: string,
  provider: string | null, input: string | undefined,
): string | undefined {
  const decision = decisions.get(scope(key, workspacePath, engine));
  return decision && decision.provider === provider && decision.input === input
    ? decision.output
    : input;
}
