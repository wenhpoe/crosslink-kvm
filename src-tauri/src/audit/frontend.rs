pub fn window_kind(label: &str) -> &'static str {
    match label {
        "main" => "main",
        "overlay" => "overlay",
        "snip" => "snip",
        "vault" => "vault",
        "sidecar" => "sidecar",
        "pip" => "pip",
        "desktop" => "desktop",
        s if s.starts_with("desktop-") => "desktop",
        s if s.starts_with("pin-") => "pin",
        _ => "other",
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Ready,
    Hidden,
    Visible,
    JavascriptError,
    Rejection,
    RenderError,
    UpdateCheck,
    UpdateAvailable,
    UpToDate,
    UpdateFailed,
    DownloadStart,
    DownloadProgress,
    InstallStart,
    Relaunch,
    InstallFailed,
    Rect,
    Arrow,
    Pen,
    Mosaic,
    Undo,
    Clear,
    SnipCancelled,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    Network,
    Timeout,
    Signature,
    Access,
    Disk,
    Syntax,
    Type,
    Reference,
    Other,
}

// The WebView can report a fixed vocabulary and numbers only.
#[tauri::command]
pub fn frontend_event(
    window: tauri::Window,
    action: Action,
    problem: Option<Problem>,
    line: Option<u32>,
    column: Option<u32>,
    bytes: Option<u64>,
    percent: Option<u8>,
) {
    let window = window_kind(window.label());
    if let Some(problem) = problem {
        tracing::error!(target:"crosslink_audit",event="frontend.failure",window,action=?action,
            kind=?problem,line,column);
    } else {
        tracing::info!(target:"crosslink_audit",event="frontend",window,action=?action,bytes,percent);
    }
}
