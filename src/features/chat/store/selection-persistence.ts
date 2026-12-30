// Order catalog reads against local selections without retaining a copy of
// every conversation while a plugin scan or an engine probe is outstanding.
let catalogRevision = 0;
export function nextCatalogRevision() {
  return ++catalogRevision;
}
