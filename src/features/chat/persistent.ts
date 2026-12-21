/** Model ids are arbitrary strings, including names inherited from Object. */
export function supportsPersistent(levels: Record<string, string[]> | undefined, id: string) {
  if (!levels || !Object.hasOwn(levels, id)) return false;
  const supported = levels[id];
  return Array.isArray(supported) && supported.includes("persistent");
}
