import type { App } from "./backend.js";

export type Connection = "ready" | "connecting" | "session_lost" | "not_connected";

export function connectionOf({ registration }: Pick<App, "registration">): Connection {
  if (!registration) return "not_connected";
  if (registration.session_state === "lost") return "session_lost";
  if (registration.session_state === "closed") return "not_connected";
  return registration.execution_ready ? "ready" : "connecting";
}

export function sessionLostReasonOf({ registration }: Pick<App, "registration">): string | null {
  if (registration?.session_state !== "lost") return null;
  return registration.session_reason?.message.trim() || registration.session_reason?.code || null;
}
