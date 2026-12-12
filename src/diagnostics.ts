import { invoke } from "@tauri-apps/api/core";

type Action =
  | "ready" | "hidden" | "visible" | "javascript_error" | "rejection" | "render_error"
  | "update_check" | "update_available" | "up_to_date" | "update_failed" | "download_start"
  | "download_progress" | "install_start" | "relaunch" | "install_failed"
  | "rect" | "arrow" | "pen" | "mosaic" | "undo" | "clear" | "snip_cancelled";

function classify(error: unknown) {
  if (error instanceof TypeError) return "type";
  if (error instanceof SyntaxError) return "syntax";
  if (error instanceof ReferenceError) return "reference";
  const text = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  if (/timeout|timed out/i.test(text)) return "timeout";
  if (/signature|public key/i.test(text)) return "signature";
  if (/network|connect|fetch|dns|request/i.test(text)) return "network";
  if (/denied|permission/i.test(text)) return "access";
  if (/disk|no space/i.test(text)) return "disk";
  return "other";
}

type Details = { error?: unknown; line?: number; column?: number; bytes?: number; percent?: number };

export function report(action: Action, details: Details = {}) {
  if (!("__TAURI_INTERNALS__" in window)) return;
  void invoke("frontend_event", {
    action,
    problem: "error" in details ? classify(details.error) : undefined,
    line: details.line,
    column: details.column,
    bytes: details.bytes,
    percent: details.percent,
  }).catch(() => console.warn("CrossLink diagnostics unavailable"));
}

export function listenForFailures() {
  window.addEventListener("error", (event) => {
    report("javascript_error", { error: event.error, line: event.lineno, column: event.colno });
  });
  window.addEventListener("unhandledrejection", (event) => report("rejection", { error: event.reason }));
  document.addEventListener("visibilitychange", () => report(document.hidden ? "hidden" : "visible"));
  report("ready");
}
