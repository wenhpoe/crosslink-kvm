use crate::{EncryptedReader, EncryptedWriter, NetError};
use crosslink_protocol::{
    BulkMessage, Edge, FileDropBehavior, FileOfferEntry, StreamQuality, FILE_CHUNK_SIZE,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Stable, truncated identifiers for matching events on the two endpoints.
pub fn audit_id(raw: &str) -> u64 {
    let digest = Sha256::digest(raw.as_bytes());
    digest[..6].iter().fold(0, |acc, &b| (acc << 8) | u64::from(b))
}

fn transfer_rate(id: &str, bytes: u64, elapsed: std::time::Duration) {
    let elapsed_ms = elapsed.as_millis() as u64;
    let bytes_per_sec = bytes.saturating_mul(1000).checked_div(elapsed_ms);
    tracing::info!(target: "crosslink_audit", event = "transfer.rate", transfer = audit_id(id),
        elapsed_ms, bytes, bytes_per_sec);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferStatus {
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgress {
    pub transfer_id: String,
    pub peer_name: String,
    pub direction: TransferDirection,
    pub status: TransferStatus,
    pub current_file: String,
    pub completed_files: u32,
    pub total_files: u32,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub saved_paths: Vec<String>,
    pub error: Option<String>,
}

/// Sanitize a relative file path received from a remote peer so it can NEVER
/// escape the destination directory (blocks `..`, roots, prefixes, null bytes).
pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, NetError> {
    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                let safe: String = s
                    .chars()
                    .map(|c| match c {
                        '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\0' => '_',
                        other => other,
                    })
                    .collect();
                if !safe.is_empty() && safe != "." && safe != ".." {
                    clean.push(safe);
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(NetError::InvalidPath(raw.to_string()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(NetError::InvalidPath(raw.to_string()));
    }
    Ok(clean)
}

/// Avoid clobbering existing files in the destination folder by adding ` (1)`, ` (2)`, etc.
fn deduplicate_destination(dest: &Path) -> PathBuf {
    if !dest.exists() {
        return dest.to_path_buf();
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for idx in 1..10_000 {
        let candidate = parent.join(format!("{stem} ({idx}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dest.to_path_buf()
}

/// Expand user-selected local files/directories into `(relative_path, absolute_path, size)`.
pub fn collect_transfer_entries(paths: &[PathBuf]) -> Result<Vec<(String, PathBuf, u64)>, NetError> {
    let mut out = Vec::new();
    for root in paths {
        if !root.exists() {
            continue;
        }
        if root.is_file() {
            let meta = std::fs::metadata(root)?;
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file.bin".to_string());
            out.push((name, root.clone(), meta.len()));
        } else if root.is_dir() {
            let base_name = root
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "folder".to_string());
            collect_dir_recursive(root, Path::new(&base_name), &mut out)?;
        }
    }
    Ok(out)
}

fn collect_dir_recursive(
    dir: &Path,
    rel_prefix: &Path,
    out: &mut Vec<(String, PathBuf, u64)>,
) -> Result<(), NetError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name();
        let rel = rel_prefix.join(&file_name);
        if path.is_file() {
            let meta = entry.metadata()?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            out.push((rel_str, path, meta.len()));
        } else if path.is_dir() {
            collect_dir_recursive(&path, &rel, out)?;
        }
    }
    Ok(())
}

pub fn build_file_offers(entries: &[(String, PathBuf, u64)]) -> (Vec<FileOfferEntry>, u64) {
    let mut total = 0u64;
    let list = entries
        .iter()
        .map(|(rel, _, size)| {
            total = total.saturating_add(*size);
            FileOfferEntry {
                relative_path: rel.clone(),
                size: *size,
            }
        })
        .collect();
    (list, total)
}

/// Result of receiving one complete item from a persistent `BulkTransfer` stream.
#[derive(Debug, Clone)]
pub enum BulkReceivedItem {
    Files {
        transfer_id: String,
        saved_paths: Vec<PathBuf>,
        drop_behavior: FileDropBehavior,
    },
    ClipboardImage {
        origin_device_id: String,
        content_hash: [u8; 32],
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
    ScreenFrame {
        device_id: String,
        monitor_index: u32,
        width: u32,
        height: u32,
        quality: StreamQuality,
        jpeg_bytes: Vec<u8>,
    },
    PinImage {
        pin_id: String,
        target_device_id: Option<String>,
        origin_device_name: String,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        entry_edge: Option<Edge>,
        normalized_pos: f32,
        carry_mode: bool,
        png_bytes: Vec<u8>,
    },
}

/// Maximum allowed PNG payload size for a floating sticky Pin image (16 MiB anti-OOM guardrail).
pub const MAX_PIN_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Send a floating sticky Pin PNG image over the `BulkTransfer` stream.
#[allow(clippy::too_many_arguments)]
pub async fn send_pin_image_bulk(
    writer: &mut EncryptedWriter,
    pin_id: String,
    target_device_id: Option<String>,
    origin_device_name: String,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    opacity: f32,
    entry_edge: Option<Edge>,
    normalized_pos: f32,
    carry_mode: bool,
    png_bytes: Vec<u8>,
) -> Result<(), NetError> {
    tracing::debug!(target: "crosslink_audit", event = "pin.send", pin_ref = audit_id(&pin_id),
        logical_width, logical_height, scale, opacity, carry_mode, bytes = png_bytes.len());
    if png_bytes.is_empty() || png_bytes.len() > MAX_PIN_IMAGE_BYTES {
        return Err(NetError::TransferCancelled(format!(
            "贴图体积无效或超过 16MB 限制 ({} bytes)",
            png_bytes.len()
        )));
    }
    writer
        .send(&BulkMessage::PinImage {
            pin_id,
            target_device_id,
            origin_device_name,
            logical_width,
            logical_height,
            scale,
            opacity,
            entry_edge,
            normalized_pos,
            carry_mode,
            png_bytes,
        })
        .await
}

/// Send a PiP / Sidecar JPEG display frame over the BulkTransfer stream.
pub async fn send_screen_frame_bulk(
    writer: &mut EncryptedWriter,
    device_id: String,
    monitor_index: u32,
    width: u32,
    height: u32,
    quality: StreamQuality,
    jpeg_bytes: Vec<u8>,
) -> Result<(), NetError> {
    writer
        .send(&BulkMessage::ScreenFrame {
            device_id,
            monitor_index,
            width,
            height,
            quality,
            jpeg_bytes,
        })
        .await
        .inspect(|_| tracing::trace!(target: "crosslink_count", frame_sent = 1u64))
}

/// Send a large clipboard PNG image over the `BulkTransfer` channel so it never blocks
/// low-latency mouse/keyboard frames on the control channel.
pub async fn send_clipboard_image_bulk(
    writer: &mut EncryptedWriter,
    origin_device_id: String,
    content_hash: [u8; 32],
    width: u32,
    height: u32,
    png_bytes: Vec<u8>,
) -> Result<(), NetError> {
    writer
        .send(&BulkMessage::ClipboardImageBulk {
            origin_device_id,
            content_hash,
            width,
            height,
            png_bytes,
        })
        .await
}

/// Stream files over an encrypted `BulkTransfer` writer with SHA-256 checksums.
pub async fn send_files<F>(
    writer: &mut EncryptedWriter,
    transfer_id: String,
    peer_name: String,
    entries: &[(String, PathBuf, u64)],
    drop_behavior: FileDropBehavior,
    mut on_progress: F,
) -> Result<(), NetError>
where
    F: FnMut(TransferProgress),
{
    let started = std::time::Instant::now();
    let total_files = entries.len() as u32;
    let total_bytes: u64 = entries.iter().map(|(_, _, sz)| *sz).sum();
    tracing::info!(target: "crosslink_audit", event = "transfer.send", transfer = audit_id(&transfer_id),
        total_files, total_bytes, kind = ?drop_behavior);
    let mut transferred_bytes = 0u64;
    let mut buf = vec![0u8; FILE_CHUNK_SIZE];

    for (idx, (rel_path, abs_path, size)) in entries.iter().enumerate() {
        let file_index = idx as u32;
        writer
            .send(&BulkMessage::FileHeader {
                transfer_id: transfer_id.clone(),
                file_index,
                total_files,
                relative_path: rel_path.clone(),
                size: *size,
                drop_behavior,
            })
            .await?;

        let mut file = File::open(abs_path).await?;
        let mut hasher = Sha256::new();
        let mut offset = 0u64;

        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            writer
                .send(&BulkMessage::FileChunk {
                    transfer_id: transfer_id.clone(),
                    file_index,
                    offset,
                    data: buf[..n].to_vec(),
                })
                .await?;
            offset += n as u64;
            transferred_bytes += n as u64;

            on_progress(TransferProgress {
                transfer_id: transfer_id.clone(),
                peer_name: peer_name.clone(),
                direction: TransferDirection::Send,
                status: TransferStatus::InProgress,
                current_file: rel_path.clone(),
                completed_files: file_index,
                total_files,
                transferred_bytes,
                total_bytes,
                saved_paths: Vec::new(),
                error: None,
            });
        }

        let sha256: [u8; 32] = hasher.finalize().into();
        writer
            .send(&BulkMessage::FileFinish {
                transfer_id: transfer_id.clone(),
                file_index,
                sha256,
            })
            .await?;
    }

    writer
        .send(&BulkMessage::TransferComplete {
            transfer_id: transfer_id.clone(),
        })
        .await?;

    transfer_rate(&transfer_id, total_bytes, started.elapsed());
    on_progress(TransferProgress {
        transfer_id,
        peer_name,
        direction: TransferDirection::Send,
        status: TransferStatus::Completed,
        current_file: String::new(),
        completed_files: total_files,
        total_files,
        transferred_bytes: total_bytes,
        total_bytes,
        saved_paths: Vec::new(),
        error: None,
    });

    Ok(())
}

/// Receive one complete bulk item (either a streamed file batch with SHA-256 verification
/// or an offloaded large clipboard PNG image) from a persistent `BulkTransfer` stream.
pub async fn receive_bulk_item<F>(
    reader: &mut EncryptedReader,
    peer_name: String,
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<BulkReceivedItem, NetError>
where
    F: FnMut(TransferProgress),
{
    fs::create_dir_all(dest_dir).await?;

    struct ActiveFile {
        file: File,
        tmp_path: PathBuf,
        final_path: PathBuf,
        rel_path: String,
        hasher: Sha256,
        expected_size: u64,
        written: u64,
    }

    let mut started = None;
    let mut active: Option<ActiveFile> = None;
    let mut saved_paths = Vec::new();
    let mut drop_behavior = FileDropBehavior::SaveOnly;
    let mut total_files = 0u32;
    let mut completed_files = 0u32;
    let mut transferred_bytes = 0u64;
    let mut observed_total_bytes = 0u64;
    let mut current_transfer_id = String::new();

    loop {
        let msg: BulkMessage = reader.recv().await?;
        match msg {
            BulkMessage::ClipboardImageBulk {
                origin_device_id,
                content_hash,
                width,
                height,
                png_bytes,
            } => {
                return Ok(BulkReceivedItem::ClipboardImage {
                    origin_device_id,
                    content_hash,
                    width,
                    height,
                    png_bytes,
                });
            }
            BulkMessage::ScreenFrame {
                device_id,
                monitor_index,
                width,
                height,
                quality,
                jpeg_bytes,
            } => {
                if quality == StreamQuality::Reserved {
                    continue;
                }
                return Ok(BulkReceivedItem::ScreenFrame {
                    device_id,
                    monitor_index,
                    width,
                    height,
                    quality,
                    jpeg_bytes,
                });
            }
            BulkMessage::PinImage {
                pin_id,
                target_device_id,
                origin_device_name,
                logical_width,
                logical_height,
                scale,
                opacity,
                entry_edge,
                normalized_pos,
                carry_mode,
                png_bytes,
            } => {
                if png_bytes.is_empty() || png_bytes.len() > MAX_PIN_IMAGE_BYTES {
                    return Err(NetError::TransferCancelled(
                        "忽略超大或空白贴图数据包".into(),
                    ));
                }
                tracing::info!(target: "crosslink_audit", event = "pin.receive", pin_ref = audit_id(&pin_id),
                    logical_width, logical_height, scale, opacity, carry_mode, bytes = png_bytes.len());
                return Ok(BulkReceivedItem::PinImage {
                    pin_id,
                    target_device_id,
                    origin_device_name,
                    logical_width,
                    logical_height,
                    scale,
                    opacity,
                    entry_edge,
                    normalized_pos,
                    carry_mode,
                    png_bytes,
                });
            }
            BulkMessage::FileHeader {
                transfer_id,
                file_index: _,
                total_files: tf,
                relative_path,
                size,
                drop_behavior: hdr_behavior,
            } => {
                if started.is_none() {
                    started = Some(std::time::Instant::now());
                    tracing::info!(target: "crosslink_audit", event = "transfer.receive", transfer = audit_id(&transfer_id), files = tf);
                }
                current_transfer_id = transfer_id;
                total_files = tf;
                drop_behavior = hdr_behavior;
                observed_total_bytes = observed_total_bytes.saturating_add(size);

                let safe_rel = sanitize_relative_path(&relative_path)?;
                let target = deduplicate_destination(&dest_dir.join(&safe_rel));
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).await?;
                }
                let mut tmp_name = target.as_os_str().to_os_string();
                tmp_name.push(".crosslink.part");
                let tmp_path = PathBuf::from(tmp_name);
                let file = File::create(&tmp_path).await?;

                active = Some(ActiveFile {
                    file,
                    tmp_path,
                    final_path: target,
                    rel_path: relative_path,
                    hasher: Sha256::new(),
                    expected_size: size,
                    written: 0,
                });
            }
            BulkMessage::FileChunk {
                transfer_id,
                file_index: _,
                offset: _,
                data,
            } => {
                if let Some(af) = active.as_mut() {
                    af.file.write_all(&data).await?;
                    af.hasher.update(&data);
                    af.written += data.len() as u64;
                    transferred_bytes += data.len() as u64;

                    on_progress(TransferProgress {
                        transfer_id,
                        peer_name: peer_name.clone(),
                        direction: TransferDirection::Receive,
                        status: TransferStatus::InProgress,
                        current_file: af.rel_path.clone(),
                        completed_files,
                        total_files,
                        transferred_bytes,
                        total_bytes: observed_total_bytes.max(transferred_bytes),
                        saved_paths: Vec::new(),
                        error: None,
                    });
                }
            }
            BulkMessage::FileFinish {
                transfer_id: _,
                file_index: _,
                sha256,
            } => {
                if let Some(mut af) = active.take() {
                    af.file.flush().await?;
                    drop(af.file);
                    let computed: [u8; 32] = af.hasher.finalize().into();
                    if computed != sha256 || af.written != af.expected_size {
                        tracing::error!(target: "crosslink_audit", event = "transfer.integrity_failed",
                            transfer = audit_id(&current_transfer_id), index = completed_files, bytes = af.written, expected = af.expected_size);
                        let _ = fs::remove_file(&af.tmp_path).await;
                        return Err(NetError::ChecksumMismatch(af.rel_path));
                    }
                    fs::rename(&af.tmp_path, &af.final_path).await?;
                    saved_paths.push(af.final_path);
                    completed_files += 1;
                }
            }
            BulkMessage::TransferComplete { transfer_id } => {
                if let Some(at) = started {
                    transfer_rate(&transfer_id, transferred_bytes, at.elapsed());
                    tracing::info!(target: "crosslink_audit", event = "transfer.verified_files",
                        transfer = audit_id(&transfer_id), verified = completed_files, expected = total_files);
                }
                on_progress(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    peer_name,
                    direction: TransferDirection::Receive,
                    status: TransferStatus::Completed,
                    current_file: String::new(),
                    completed_files,
                    total_files,
                    transferred_bytes,
                    total_bytes: observed_total_bytes.max(transferred_bytes),
                    saved_paths: saved_paths
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect(),
                    error: None,
                });
                return Ok(BulkReceivedItem::Files {
                    transfer_id,
                    saved_paths,
                    drop_behavior,
                });
            }
            BulkMessage::TransferCancel {
                transfer_id,
                reason,
            } => {
                if let Some(af) = active.take() {
                    drop(af.file);
                    let _ = fs::remove_file(&af.tmp_path).await;
                }
                on_progress(TransferProgress {
                    transfer_id: if transfer_id.is_empty() {
                        current_transfer_id
                    } else {
                        transfer_id
                    },
                    peer_name,
                    direction: TransferDirection::Receive,
                    status: TransferStatus::Cancelled,
                    current_file: String::new(),
                    completed_files,
                    total_files,
                    transferred_bytes,
                    total_bytes: observed_total_bytes,
                    saved_paths: Vec::new(),
                    error: Some(reason.clone()),
                });
                return Err(NetError::TransferCancelled(reason));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_path_traversal() {
        assert!(sanitize_relative_path("../secret.txt").is_err());
        assert!(sanitize_relative_path("a/../../etc/passwd").is_err());
        assert!(sanitize_relative_path("/etc/passwd").is_err());
        assert_eq!(
            sanitize_relative_path("docs\\report.pdf").unwrap(),
            PathBuf::from("docs").join("report.pdf")
        );
    }
}
