import "./chat-ipc-test-fixture";
import { vi } from "vitest";

// Event-only suites exercise the receiver without a working send path.
vi.mock("@/lib/ipc", () => ({ ipc: { rescanSessions: vi.fn(async () => {}) } }));
