// Small helpers to read what GitHub gives. No I/O here.

export function hasFrom(issue, label) {
  return (issue.labels ?? []).some((l) => (typeof l === "string" ? l : l?.name) === label);
}

/** The text without the hidden lines this worker starts its issues with. */
export function stripMarkers(body) {
  return String(body ?? "").replace(/^(?:<!--[^\n]*-->[ \t]*\r?\n)+/, "").replace(/^<!-- andruna-[a-z]+:[^\n]*-->$/gm, "");
}
