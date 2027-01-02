import type { Lookup } from "./locations";
import { typescriptSymbols } from "./typescript-symbols";

self.onmessage = (event: MessageEvent<Lookup>) => {
  self.postMessage(typescriptSymbols(event.data));
};
