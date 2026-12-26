import { createContext, type MutableRefObject } from "react";

export type RevealGrant = (sessionKey: string, seq: number) => void;

// One conversation pane owns the connection between its strip and timeline.
export const GrantNavigationContext = createContext<MutableRefObject<RevealGrant | null> | null>(null);
