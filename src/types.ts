export interface SessionInfo {
  id: string;
  agent: string;
  state: "Idle" | "Busy" | "WaitingPermission";
  workingDir: string | null;
  /** Stable, user-facing session number shown in /list and the widget. */
  index: number;
}

export interface StoredMessage {
  id: number;
  sessionId: string;
  source: string;
  text: string;
  timestamp: number;
}
