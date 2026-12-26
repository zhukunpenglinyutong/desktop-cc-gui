import { createContext, type MutableRefObject } from "react";

/** Capture the visible timeline before dispatch. Its completion callback
 * expires on a newer send, navigation or tab switch. */
export type PrepareFollow = () => (() => void) | undefined;
export const SendFollowContext = createContext<MutableRefObject<PrepareFollow | null> | null>(null);
