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

const MAX_VAULT_ITEMS: usize = 80;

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

/// Generate a lightweight 280px-wide JPEG data URL thumbnail from PNG bytes.
pub fn make_png_thumbnail_data_url(png_bytes: &[u8]) -> Option<String> {
    let img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png).ok()?;
    let max_w = 280u32;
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
    let mut jpg = Vec::with_capacity(8192);
    let mut enc = JpegEncoder::new_with_quality(&mut jpg, 68);
    enc.encode(rgb.as_raw(), w, h, ColorType::Rgb8.into()).ok()?;
    Some(format!("data:image/jpeg;base64,{}", BASE64.encode(jpg)))
}

impl ClipboardVault {
    pub fn load_or_new() -> Self {
        Self::load_from_path(vault_disk_path())
    }

    pub fn load_from_path(disk_path: PathBuf) -> Self {
        let items = fs::read_to_string(&disk_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<VaultItem>>(&raw).ok())
            .unwrap_or_default();
        Self { items, disk_path }
    }

    pub fn items(&self) -> &[VaultItem] {
        &self.items
    }

    fn save_disk(&self) {
        if let Some(parent) = self.disk_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Persist text/files/thumbs cleanly (capped at 60 items on disk).
        let persisted: Vec<&VaultItem> = self.items.iter().take(60).collect();
        if let Ok(json) = serde_json::to_string(&persisted) {
            let _ = fs::write(&self.disk_path, json);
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
            self.save_disk();
            return;
        }
        let preview: String = text.chars().take(120).collect();
        let size_bytes = text.len() as u64;
        self.push_item(VaultItem {
            id: Uuid::new_v4().to_string(),
            timestamp,
            source_device,
            kind: ClipboardEntryKind::Text,
            summary: preview,
            full_text: Some(text),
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
        let hash_hex = hex::encode(content_hash);
        if let Some(pos) = self.items.iter().position(|i| i.content_hash_hex == hash_hex) {
            let mut item = self.items.remove(pos);
            item.timestamp = timestamp;
            item.source_device = source_device;
            if item.image_png_bytes.is_none() {
                item.image_png_bytes = Some(png_bytes);
            }
            self.items.insert(0, item);
            return;
        }
        let thumb = make_png_thumbnail_data_url(&png_bytes);
        let size_bytes = png_bytes.len() as u64;
        self.push_item(VaultItem {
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
            self.save_disk();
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

    fn push_item(&mut self, item: VaultItem) {
        self.items.insert(0, item);
        // Trim unpinned oldest items beyond MAX_VAULT_ITEMS.
        while self.items.len() > MAX_VAULT_ITEMS {
            if let Some(idx) = self.items.iter().rposition(|i| !i.pinned) {
                self.items.remove(idx);
            } else {
                break;
            }
        }
        self.save_disk();
    }

    pub fn toggle_pin(&mut self, id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.pinned = !item.pinned;
            self.save_disk();
            return true;
        }
        false
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.len() != before {
            self.save_disk();
            true
        } else {
            false
        }
    }

    pub fn clear_unpinned(&mut self) {
        self.items.retain(|i| i.pinned);
        self.save_disk();
    }

    pub fn get(&self, id: &str) -> Option<&VaultItem> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn latest_text(&self) -> Option<String> {
        self.items
            .iter()
            .find_map(|i| i.full_text.as_ref().cloned())
    }

    /// Return pinned items first, followed by newest unpinned items.
    pub fn list_sorted(&self) -> Vec<VaultItem> {
        let mut out = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if item.pinned {
                out.push(item.clone());
            }
        }
        for item in &self.items {
            if !item.pinned {
                out.push(item.clone());
            }
        }
        out
    }
}
