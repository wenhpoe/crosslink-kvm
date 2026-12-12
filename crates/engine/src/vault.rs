use crate::state::ClipboardEntryKind;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, ImageFormat};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

const MAX_VAULT_ITEMS: usize = 60;
const HARD_MAX_VAULT_ITEMS: usize = 80;
/// Strict RAM budget for full lossless PNG payloads kept in memory for instant re-paste.
/// Older image items automatically drop raw PNG bytes while retaining their ~4 KB JPEG thumbnails.
const MAX_VAULT_PNG_RAM_BYTES: usize = 24 * 1024 * 1024;
const MAX_VAULT_PNG_ITEMS: usize = 6;
/// Prevent accidentally copying a 50 MB log dump from exploding RAM or vault JSON serialization.
const MAX_VAULT_TEXT_BYTES: usize = 256 * 1024;
/// Truncate `full_text` in IPC snapshots so `EngineSnapshot` stays lightweight (< 30 KB);
/// full text remains intact in Rust RAM for `paste_vault_item`.
const MAX_SNAPSHOT_FULL_TEXT_CHARS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultItem {
    pub id: String,
    pub timestamp: String,
    pub source_device: String,
    pub kind: ClipboardEntryKind,
    pub summary: String,
    pub full_text: Option<String>,
    /// Compact base64 JPEG thumbnail (`data:image/jpeg;base64,...`) for instant Vault preview.
    pub image_thumb_url: Option<String>,
    /// Full lossless PNG bytes held in RAM for instant re-paste (omitted from JSON snapshot/disk).
    #[serde(skip)]
    pub image_png_bytes: Option<Vec<u8>>,
    pub file_paths: Vec<String>,
    pub size_bytes: u64,
    pub pinned: bool,
    pub content_hash_hex: String,
}

pub struct ClipboardVault {
    items: Vec<VaultItem>,
    disk_path: PathBuf,
}

fn vault_disk_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CrossLink")
        .join("clipboard_vault.json")
}

/// Generate a lightweight 220px-wide JPEG data URL thumbnail (~3-6 KB) from PNG bytes.
pub fn make_png_thumbnail_data_url(png_bytes: &[u8]) -> Option<String> {
    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png).ok()?;
    let max_w = 220u32;
    let resized = if img.width() > max_w {
        let new_h = ((img.height() as f64) * (max_w as f64 / img.width() as f64))
            .round()
            .max(1.0) as u32;
        img.resize_exact(max_w, new_h, FilterType::Triangle)
    } else {
        img
    };
    let rgb = resized.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut jpg = Vec::with_capacity(6144);
    let mut enc = JpegEncoder::new_with_quality(&mut jpg, 62);
    enc.encode(rgb.as_raw(), w, h, ColorType::Rgb8.into()).ok()?;
    Some(format!("data:image/jpeg;base64,{}", BASE64.encode(jpg)))
}

fn cap_text_bytes(mut text: String) -> String {
    if text.len() <= MAX_VAULT_TEXT_BYTES {
        return text;
    }
    let mut cut = MAX_VAULT_TEXT_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text
}

impl ClipboardVault {
    pub fn load_or_new() -> Self {
        Self::load_from_path(vault_disk_path())
    }

    pub fn load_from_path(disk_path: PathBuf) -> Self {
        let mut items = fs::read_to_string(&disk_path)
            .inspect_err(|e| tracing::debug!(target: "crosslink_audit", event = "vault.read_unavailable", kind = ?e.kind()))
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<VaultItem>>(&raw)
                .inspect_err(|e| tracing::warn!(target: "crosslink_audit", event = "vault.invalid", line = e.line())).ok())
            .unwrap_or_default();
        if items.len() > HARD_MAX_VAULT_ITEMS {
            items.truncate(HARD_MAX_VAULT_ITEMS);
        }
        tracing::info!(target: "crosslink_audit", event = "vault.loaded", items = items.len());
        Self { items, disk_path }
    }

    pub fn items(&self) -> &[VaultItem] {
        &self.items
    }

    /// Build serialized JSON payload for async disk persistence (never blocks RwLock with disk I/O).
    pub fn prepare_disk_payload(&self) -> Option<(PathBuf, String)> {
        let persisted: Vec<&VaultItem> = self.items.iter().take(MAX_VAULT_ITEMS).collect();
        let json = serde_json::to_string(&persisted).ok()?;
        Some((self.disk_path.clone(), json))
    }

    pub fn write_disk_payload(path: PathBuf, json: String) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        let result = fs::write(&tmp, json.as_bytes()).and_then(|_| {
            fs::rename(&tmp, &path).or_else(|_| fs::write(&path, json.as_bytes()))
        });
        match result {
            Ok(()) => tracing::debug!(target: "crosslink_audit", event = "vault.saved"),
            Err(e) => tracing::error!(target: "crosslink_audit", event = "vault.save_failed", kind = ?e.kind()),
        }
    }

    fn save_disk_blocking(&self) {
        if let Some((p, json)) = self.prepare_disk_payload() {
            Self::write_disk_payload(p, json);
        }
    }

    fn enforce_memory_budget(&mut self) {
        // 1. Trim oldest unpinned items past soft cap, and hard-cap total entries to prevent unbounded growth.
        while self.items.len() > MAX_VAULT_ITEMS {
            if let Some(idx) = self.items.iter().rposition(|i| !i.pinned) {
                self.items.remove(idx);
            } else {
                break;
            }
        }
        if self.items.len() > HARD_MAX_VAULT_ITEMS {
            self.items.truncate(HARD_MAX_VAULT_ITEMS);
        }

        // 2. Enforce strict RAM ceiling on raw PNG payloads (<= 24 MB & <= 6 recent images).
        let mut kept_pngs = 0usize;
        let mut total_png_bytes = 0usize;
        for item in &mut self.items {
            if let Some(ref png) = item.image_png_bytes {
                let sz = png.len();
                if kept_pngs < MAX_VAULT_PNG_ITEMS && total_png_bytes + sz <= MAX_VAULT_PNG_RAM_BYTES
                {
                    kept_pngs += 1;
                    total_png_bytes += sz;
                } else {
                    item.image_png_bytes = None;
                }
            }
        }
    }

    pub fn record_text(
        &mut self,
        timestamp: String,
        source_device: String,
        text: String,
        content_hash: [u8; 32],
    ) {
        let hash_hex = hex::encode(content_hash);
        if let Some(pos) = self.items.iter().position(|i| i.content_hash_hex == hash_hex) {
            let mut item = self.items.remove(pos);
            item.timestamp = timestamp;
            item.source_device = source_device;
            self.items.insert(0, item);
            self.save_disk_blocking();
            return;
        }
        let size_bytes = text.len() as u64;
        let capped = cap_text_bytes(text);
        let preview: String = capped.chars().take(120).collect();
        self.push_item(VaultItem {
            id: Uuid::new_v4().to_string(),
            timestamp,
            source_device,
            kind: ClipboardEntryKind::Text,
            summary: preview,
            full_text: Some(capped),
            image_thumb_url: None,
            image_png_bytes: None,
            file_paths: Vec::new(),
            size_bytes,
            pinned: false,
            content_hash_hex: hash_hex,
        });
    }

    pub fn record_image(
        &mut self,
        timestamp: String,
        source_device: String,
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
        content_hash: [u8; 32],
    ) {
        let thumb = make_png_thumbnail_data_url(&png_bytes);
        self.record_image_with_thumb(
            timestamp,
            source_device,
            width,
            height,
            png_bytes,
            thumb,
            content_hash,
        );
    }

    /// Lock-friendly variant where thumbnail JPEG encoding happens *before* acquiring `inner.write()`.
    pub fn record_image_with_thumb(
        &mut self,
        timestamp: String,
        source_device: String,
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
        thumb: Option<String>,
        content_hash: [u8; 32],
    ) {
        let hash_hex = hex::encode(content_hash);
        if let Some(pos) = self.items.iter().position(|i| i.content_hash_hex == hash_hex) {
            let mut item = self.items.remove(pos);
            item.timestamp = timestamp;
            item.source_device = source_device;
            if item.image_png_bytes.is_none() {
                item.image_png_bytes = Some(png_bytes);
            }
            if item.image_thumb_url.is_none() {
                item.image_thumb_url = thumb;
            }
            self.items.insert(0, item);
            self.enforce_memory_budget();
            return;
        }
        let size_bytes = png_bytes.len() as u64;
        self.push_item_no_disk(VaultItem {
            id: Uuid::new_v4().to_string(),
            timestamp,
            source_device,
            kind: ClipboardEntryKind::Image,
            summary: format!("图片 {width}×{height}"),
            full_text: None,
            image_thumb_url: thumb,
            image_png_bytes: Some(png_bytes),
            file_paths: Vec::new(),
            size_bytes,
            pinned: false,
            content_hash_hex: hash_hex,
        });
    }

    pub fn record_files(
        &mut self,
        timestamp: String,
        source_device: String,
        summary: String,
        file_paths: Vec<String>,
        size_bytes: u64,
        content_hash: [u8; 32],
    ) {
        let hash_hex = hex::encode(content_hash);
        if let Some(pos) = self.items.iter().position(|i| i.content_hash_hex == hash_hex) {
            let mut item = self.items.remove(pos);
            item.timestamp = timestamp;
            item.source_device = source_device;
            if !file_paths.is_empty() {
                item.file_paths = file_paths;
            }
            self.items.insert(0, item);
            self.save_disk_blocking();
            return;
        }
        self.push_item(VaultItem {
            id: Uuid::new_v4().to_string(),
            timestamp,
            source_device,
            kind: ClipboardEntryKind::Files,
            summary,
            full_text: None,
            image_thumb_url: None,
            image_png_bytes: None,
            file_paths,
            size_bytes,
            pinned: false,
            content_hash_hex: hash_hex,
        });
    }

    fn push_item_no_disk(&mut self, item: VaultItem) {
        self.items.insert(0, item);
        self.enforce_memory_budget();
    }

    fn push_item(&mut self, item: VaultItem) {
        self.push_item_no_disk(item);
        self.save_disk_blocking();
    }

    pub fn toggle_pin(&mut self, id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.pinned = !item.pinned;
            self.save_disk_blocking();
            return true;
        }
        false
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.len() != before {
            self.save_disk_blocking();
            true
        } else {
            false
        }
    }

    pub fn clear_unpinned(&mut self) {
        self.items.retain(|i| i.pinned);
        self.save_disk_blocking();
    }

    pub fn get(&self, id: &str) -> Option<&VaultItem> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn latest_text(&self) -> Option<String> {
        self.items
            .iter()
            .find_map(|i| i.full_text.as_ref().cloned())
    }

    /// Return pinned items first, followed by newest unpinned items (compact IPC-friendly clones;
    /// NEVER clones raw multi-MB `image_png_bytes` buffers!).
    pub fn list_sorted(&self) -> Vec<VaultItem> {
        let compact = |item: &VaultItem| -> VaultItem {
            let full_text = item.full_text.as_ref().map(|txt| {
                if txt.chars().count() > MAX_SNAPSHOT_FULL_TEXT_CHARS {
                    txt.chars().take(MAX_SNAPSHOT_FULL_TEXT_CHARS).collect()
                } else {
                    txt.clone()
                }
            });
            VaultItem {
                id: item.id.clone(),
                timestamp: item.timestamp.clone(),
                source_device: item.source_device.clone(),
                kind: item.kind.clone(),
                summary: item.summary.clone(),
                full_text,
                image_thumb_url: item.image_thumb_url.clone(),
                image_png_bytes: None,
                file_paths: item.file_paths.clone(),
                size_bytes: item.size_bytes,
                pinned: item.pinned,
                content_hash_hex: item.content_hash_hex.clone(),
            }
        };
        let mut out = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if item.pinned {
                out.push(compact(item));
            }
        }
        for item in &self.items {
            if !item.pinned {
                out.push(compact(item));
            }
        }
        out
    }

    #[cfg(test)]
    pub fn total_png_ram_bytes(&self) -> usize {
        self.items
            .iter()
            .filter_map(|i| i.image_png_bytes.as_ref())
            .map(|b| b.len())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_enforces_strict_png_ram_budget_and_item_cap() {
        let tmp = std::env::temp_dir().join(format!("crosslink-vault-test-{}.json", Uuid::new_v4()));
        let mut vault = ClipboardVault::load_from_path(tmp.clone());

        // Insert 12 synthetic 5 MB "PNG" payloads (60 MB raw) -> must stay <= 24 MB & <= 6 PNGs!
        for idx in 0..12u8 {
            let fake_png = vec![idx; 5 * 1024 * 1024];
            let mut hash = [0u8; 32];
            hash[0] = idx;
            vault.record_image_with_thumb(
                "12:00:00".into(),
                "Mac".into(),
                2880,
                1800,
                fake_png,
                Some("data:image/jpeg;base64,abc".into()),
                hash,
            );
        }

        assert!(
            vault.total_png_ram_bytes() <= MAX_VAULT_PNG_RAM_BYTES,
            "PNG RAM budget exceeded: {}",
            vault.total_png_ram_bytes()
        );
        let retained_pngs = vault
            .items()
            .iter()
            .filter(|i| i.image_png_bytes.is_some())
            .count();
        assert!(retained_pngs <= MAX_VAULT_PNG_ITEMS);
        // All 12 thumbnails should still exist for instant UI preview!
        assert_eq!(vault.items().len(), 12);
        let _ = fs::remove_file(&tmp);
    }
}
