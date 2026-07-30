/**
 * Pure display-name formatter shared conceptually with the IM side: the
 * leading #<index> must match what /switch <n> takes, so the widget and IM
 * never disagree about which number points at which session.
 */
export function sessionName(s: { id: string; agent: string; workingDir: string | null; index: number }): string {
  const dir = s.workingDir ? (s.workingDir.split("/").pop() || "~") : "~";
  return `#${s.index} ${dir} [${s.agent}]`;
}
