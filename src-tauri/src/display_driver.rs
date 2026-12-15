//! Launch only the pinned, upstream-signed portable manager selected locally.
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;
use tauri_plugin_dialog::DialogExt;
use tokio::process::Command;

const NAME: &str = "VirtualDriverControl-2.0.1-x64.exe";
const BYTES: u64 = 111_205_792;
const SHA256: &str = "875b905fdc1b4b589f99bf96cdfa31cb3b813e7755738645326cee80e275f1cc";

fn verified_file(path: &Path) -> Result<File, String> {
    if path.file_name().and_then(|s| s.to_str()) != Some(NAME) {
        return Err(format!("请选择官方发布的 {NAME}"));
    }
    // FILE_SHARE_READ prevents writes and deletion until launch returns.
    let mut file = OpenOptions::new().read(true).share_mode(1).open(path)
        .map_err(|_| "无法打开管理器，请确认文件已下载完成")?;
    let meta = file.metadata().map_err(|_| "无法读取文件信息")?;
    if !meta.is_file() || meta.len() != BYTES {
        return Err("文件长度不符，请重新下载指定版本".into());
    }
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|_| "读取管理器失败")?;
    if format!("{:x}", digest.finalize()) != SHA256 {
        return Err("文件校验失败，已取消打开".into());
    }
    Ok(file)
}

async fn check_signature(path: &Path) -> Result<(), String> {
    let system = std::env::var_os("SystemRoot").ok_or("无法定位 Windows")?;
    let shell = Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = r#"
        $ErrorActionPreference = 'Stop'
        $signature = Get-AuthenticodeSignature -LiteralPath $env:CROSSLINK_LOCAL_MANAGER
        if ($signature.Status -ne 'Valid') { exit 1 }
        if ($signature.SignerCertificate.Subject -notlike 'CN=SignPath Foundation,*') { exit 2 }
    "#;
    let mut command = Command::new(shell);
    command.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CROSSLINK_LOCAL_MANAGER", path)
        .kill_on_drop(true)
        .creation_flags(0x08000000);
    let result = tokio::time::timeout(Duration::from_secs(20), command.output()).await
        .map_err(|_| "签名检查超时")?.map_err(|_| "无法启动 Windows 签名检查")?;
    if !result.status.success() { return Err("Windows 未能验证厂商签名，已取消打开".into()); }
    Ok(())
}

pub async fn select_and_open(window: tauri::WebviewWindow) -> Result<bool, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    window.dialog().file().set_title(format!("选择已下载的 {NAME}"))
        .add_filter("Virtual Driver Control", &["exe"])
        .pick_file(move |file| { let _ = tx.send(file); });
    let Some(selection) = rx.await.map_err(|_| "文件选择已中断")? else { return Ok(false) };
    let selected = selection.into_path().map_err(|_| "请选择本地文件")?;
    let (path, guard) = tokio::task::spawn_blocking(move || {
        let path = selected.canonicalize().map_err(|_| "找不到选择的文件")?;
        if !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))) {
            return Err("请选择本地磁盘上的管理器".to_owned());
        }
        Ok((path.clone(), verified_file(&path)?))
    }).await.map_err(|_| "校验任务中断")??;
    check_signature(&path).await?;
    let mut child = Command::new(&path).spawn().map_err(|_| "无法打开管理器，请检查本机权限")?;
    drop(guard);
    tauri::async_runtime::spawn(async move {
        if child.wait().await.is_err() { tracing::warn!("无法读取显示管理器退出状态"); }
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unrelated_or_missing_binary() {
        assert!(verified_file(Path::new("other.exe")).is_err());
        assert!(verified_file(&std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()).join(NAME)).is_err());
    }

    #[test]
    fn resolves_windows_powershell_executable_path() {
        let system = std::env::var_os("SystemRoot").expect("SystemRoot env var");
        let shell = Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        assert!(shell.is_file(), "expected PowerShell binary at {}", shell.display());
    }
}
