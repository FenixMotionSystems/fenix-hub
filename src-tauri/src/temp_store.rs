use anyhow::{anyhow, Result};
use fenix_hub_core::content::{ContentData, ContentItem, ContentType};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MAX_HISTORY_ITEMS: usize = 25;

/// A folder younger than this may still be waiting for its `meta.json`.
const ORPHAN_MIN_AGE: Duration = Duration::from_secs(10 * 60);

/// Initialize the clipboard directory. Does NOT wipe existing content —
/// history is preserved across restarts.
pub fn prepare() -> Result<()> {
    base_dir()?;
    Ok(())
}

/// Delete item folders that can never be shown: bytes without `meta.json`, or
/// `meta.json` without bytes. Only touches folders named like an item id.
fn remove_orphans(base: &Path, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(base) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_item = entry.file_type().is_ok_and(|kind| kind.is_dir())
            && uuid::Uuid::parse_str(&entry.file_name().to_string_lossy()).is_ok();
        let is_old = entry
            .metadata()
            .and_then(|info| info.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age >= min_age));
        if !is_item || !is_old {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&path) else {
            continue;
        };
        let (mut has_meta, mut has_data) = (false, false);
        for file in files.flatten() {
            if file.file_name() == "meta.json" {
                has_meta = true;
            } else {
                has_data = true;
            }
        }
        if !(has_meta && has_data) && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[derive(Serialize, Deserialize)]
struct StoredMeta {
    id: String,
    content_type: String,
    preview: String,
    size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_name: Option<String>,
    created_at: u64,
    /// "text" | "bytes"
    data_kind: String,
}

/// Save item metadata to `{id}/meta.json`. Call after writing content.
pub fn write_item_meta(item: &ContentItem, data_kind: &str) -> Result<()> {
    let meta = StoredMeta {
        id: item.id.clone(),
        content_type: format!("{:?}", item.content_type).to_lowercase(),
        preview: item.preview.clone(),
        size_bytes: item.size_bytes,
        mime_type: item.mime_type.clone(),
        file_name: item.file_name.clone(),
        created_at: item.created_at,
        data_kind: data_kind.to_string(),
    };
    let item_dir = base_dir()?.join(&item.id);
    std::fs::create_dir_all(&item_dir)?;
    let json = serde_json::to_string(&meta).map_err(|e| anyhow!(e))?;
    std::fs::write(item_dir.join("meta.json"), json.as_bytes())?;
    Ok(())
}

/// Save text content to `{id}/content.txt`.
pub fn write_text_content(item_id: &str, text: &str) -> Result<()> {
    let item_dir = base_dir()?.join(item_id);
    std::fs::create_dir_all(&item_dir)?;
    std::fs::write(item_dir.join("content.txt"), text.as_bytes())?;
    Ok(())
}

/// Save binary content to `{id}/{file_name}`. Returns the full path.
pub fn write_item_bytes(item_id: &str, file_name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let item_dir = base_dir()?.join(item_id);
    std::fs::create_dir_all(&item_dir)?;
    let safe_name = sanitize_file_name(file_name);
    let path = item_dir.join(if safe_name.is_empty() {
        format!("fenixhub-{}", item_id)
    } else {
        safe_name
    });
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Bring an existing file into `{id}/{file_name}` and return its new path.
/// The source stays where it is: hard link when possible, copy otherwise.
pub fn import_item_file(item_id: &str, file_name: &str, source: &Path) -> Result<PathBuf> {
    import_file_into(&base_dir()?.join(item_id), item_id, file_name, source)
}

fn import_file_into(
    item_dir: &Path,
    item_id: &str,
    file_name: &str,
    source: &Path,
) -> Result<PathBuf> {
    std::fs::create_dir_all(item_dir)?;
    let safe_name = sanitize_file_name(file_name);
    let path = item_dir.join(if safe_name.is_empty() {
        format!("fenixhub-{}", item_id)
    } else {
        safe_name
    });
    if std::fs::hard_link(source, &path).is_err() {
        std::fs::copy(source, &path)?;
    }
    Ok(path)
}

/// Load all persisted clipboard items from disk. Called on startup to
/// restore history. Items with corrupt/missing data are skipped.
pub fn load_all_items() -> Vec<ContentItem> {
    let Ok(base) = base_dir() else { return vec![] };
    load_items_from(&base)
}

/// Up to 0.4.0 the bytes of an item were saved under a different id than its
/// `meta.json`, so images and files never came back after a restart. Find the
/// folder that holds the bytes (same name and size, closest in time) and move
/// them next to their metadata.
fn rejoin_split_item(base: &Path, item_dir: &Path, meta: &StoredMeta) -> Option<PathBuf> {
    let name = sanitize_file_name(meta.file_name.as_deref()?);
    if name.is_empty() {
        return None;
    }
    let (_, source) = std::fs::read_dir(base)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| dir.is_dir() && !dir.join("meta.json").exists())
        .filter_map(|dir| {
            let file = dir.join(&name);
            let info = std::fs::metadata(&file).ok()?;
            if !info.is_file() || info.len() != meta.size_bytes {
                return None;
            }
            let modified = info
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis() as u64;
            Some((modified.abs_diff(meta.created_at), file))
        })
        .min_by_key(|(distance, _)| *distance)?;

    let target = item_dir.join(&name);
    std::fs::rename(&source, &target).ok()?;
    // Only goes away if it is empty now.
    if let Some(old_dir) = source.parent() {
        std::fs::remove_dir(old_dir).ok();
    }
    Some(target)
}

fn load_items_from(base: &Path) -> Vec<ContentItem> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return vec![];
    };

    let mut items = Vec::new();
    for entry in entries.flatten() {
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let meta_path = dir_path.join("meta.json");
        if !meta_path.exists() {
            continue;
        }
        let Ok(json) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<StoredMeta>(&json) else {
            continue;
        };

        let content_type = match meta.content_type.as_str() {
            "image" => ContentType::Image,
            "file" => ContentType::File,
            "folder" => ContentType::Folder,
            _ => ContentType::Text,
        };

        let data = match meta.data_kind.as_str() {
            "text" => {
                let text_path = dir_path.join("content.txt");
                match std::fs::read_to_string(&text_path) {
                    Ok(text) => ContentData::Text(text),
                    Err(_) => continue,
                }
            }
            _ => {
                // Find the data file (any file that is not meta.json)
                let Ok(files) = std::fs::read_dir(&dir_path) else {
                    continue;
                };
                let data_file = files
                    .flatten()
                    .find(|e| e.file_name() != "meta.json")
                    .map(|e| e.path())
                    .or_else(|| rejoin_split_item(base, &dir_path, &meta));
                match data_file {
                    Some(path) => ContentData::FilePath(path),
                    None => {
                        tracing::warn!("History item {} has no data on disk, skipped", meta.id);
                        continue;
                    }
                }
            }
        };

        items.push(ContentItem {
            id: meta.id,
            content_type,
            preview: meta.preview,
            size_bytes: meta.size_bytes,
            mime_type: meta.mime_type,
            file_name: meta.file_name,
            data,
            created_at: meta.created_at,
        });
    }
    items
}

/// Remove the oldest items from disk (and return their IDs) so that at most
/// `max` items remain. The caller is responsible for evicting them from the
/// in-memory HashMap as well.
///
/// Folders that are not a whole item go first: they are never shown, so they
/// must not take up disk nor one of the `max` places.
pub fn enforce_fifo(max: usize) -> Result<Vec<String>> {
    enforce_fifo_in(&base_dir()?, max, ORPHAN_MIN_AGE)
}

fn enforce_fifo_in(base: &Path, max: usize, orphan_min_age: Duration) -> Result<Vec<String>> {
    let orphans = remove_orphans(base, orphan_min_age);
    if orphans > 0 {
        tracing::info!("FIFO removed {orphans} orphan folder(s)");
    }
    let Ok(entries) = std::fs::read_dir(base) else {
        return Ok(vec![]);
    };

    let mut items: Vec<(u64, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let meta_path = path.join("meta.json");
        if !meta_path.exists() {
            continue;
        }
        let Ok(json) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<StoredMeta>(&json) else {
            continue;
        };
        items.push((meta.created_at, meta.id, path));
    }

    if items.len() <= max {
        return Ok(vec![]);
    }

    // Sort ascending by timestamp so we remove oldest first
    items.sort_by_key(|(ts, _, _)| *ts);
    let to_remove = items.len() - max;
    let mut evicted = Vec::new();
    for (_, id, path) in items.iter().take(to_remove) {
        if std::fs::remove_dir_all(path).is_ok() {
            evicted.push(id.clone());
        }
    }
    Ok(evicted)
}

/// Remove a single item directory by its ID.
pub fn remove_item(item_id: &str) -> Result<()> {
    let item_dir = base_dir()?.join(item_id);
    if item_dir.exists() {
        std::fs::remove_dir_all(&item_dir)?;
    }
    Ok(())
}

fn base_dir() -> Result<PathBuf> {
    let dir = dirs::cache_dir()
        .ok_or_else(|| anyhow!("Cannot determine cache directory"))?
        .join("fenix-hub")
        .join("clipboard");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn sanitize_file_name(file_name: &str) -> String {
    file_name
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => ch,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempBase(PathBuf);

    impl TempBase {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("fenix-hub-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, dir: &str, file: &str, bytes: &[u8]) {
            let dir = self.0.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), bytes).unwrap();
        }

        fn put_meta(&self, id: &str, content_type: &str, file_name: &str, size: u64) {
            self.put_meta_at(id, content_type, file_name, size, 1);
        }

        fn put_meta_at(&self, id: &str, content_type: &str, file_name: &str, size: u64, at: u64) {
            let meta = StoredMeta {
                id: id.into(),
                content_type: content_type.into(),
                preview: file_name.into(),
                size_bytes: size,
                mime_type: None,
                file_name: Some(file_name.into()),
                created_at: at,
                data_kind: "bytes".into(),
            };
            self.put(id, "meta.json", &serde_json::to_vec(&meta).unwrap());
        }
    }

    impl Drop for TempBase {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn bytes_of(item: &ContentItem) -> Vec<u8> {
        match &item.data {
            ContentData::FilePath(path) => std::fs::read(path).unwrap(),
            other => panic!("expected a file, got {other:?}"),
        }
    }

    #[test]
    fn folders_come_back_as_folders() {
        let base = TempBase::new();
        base.put_meta("a", "folder", "cosas.zip", 3);
        base.put("a", "cosas.zip", b"zip");
        let items = load_items_from(&base.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content_type, ContentType::Folder);
    }

    #[test]
    fn items_split_by_older_versions_are_rejoined() {
        let base = TempBase::new();
        base.put_meta("meta-id", "image", "foto.png", 4);
        base.put("bytes-id", "foto.png", b"good");
        base.put("other-id", "foto.png", b"another size");
        let items = load_items_from(&base.0);
        assert_eq!(items.len(), 1);
        assert_eq!(bytes_of(&items[0]), b"good");
        assert!(!base.0.join("bytes-id").exists());
        assert!(base.0.join("other-id").exists());
        // And the next start finds them without help.
        assert_eq!(load_items_from(&base.0).len(), 1);
    }

    #[test]
    fn an_item_without_bytes_never_takes_those_of_another() {
        let base = TempBase::new();
        base.put_meta("lost", "image", "foto.png", 4);
        base.put_meta("kept", "image", "foto.png", 4);
        base.put("kept", "foto.png", b"mine");
        let items = load_items_from(&base.0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "kept");
    }

    #[test]
    fn orphans_are_removed_and_whole_items_stay() {
        let base = TempBase::new();
        let [whole, only_bytes, only_meta] = [(); 3].map(|_| uuid::Uuid::new_v4().to_string());
        base.put_meta(&whole, "image", "a.png", 1);
        base.put(&whole, "a.png", b"a");
        base.put(&only_bytes, "b.png", b"b");
        base.put_meta(&only_meta, "image", "c.png", 1);
        base.put("not-an-item", "d.png", b"d");

        assert_eq!(remove_orphans(&base.0, ORPHAN_MIN_AGE), 0, "too recent");
        assert_eq!(remove_orphans(&base.0, Duration::ZERO), 2);
        assert!(base.0.join(&whole).join("a.png").exists());
        assert!(base.0.join("not-an-item").exists());
        assert!(!base.0.join(&only_bytes).exists());
        assert!(!base.0.join(&only_meta).exists());
    }

    #[test]
    fn item_26_pushes_out_the_first_one_with_its_file() {
        let base = TempBase::new();
        let ids: Vec<String> = (0..MAX_HISTORY_ITEMS + 1)
            .map(|_| uuid::Uuid::new_v4().to_string())
            .collect();
        for (n, id) in ids.iter().enumerate() {
            base.put_meta_at(id, "image", "a.png", 1, n as u64);
            base.put(id, "a.png", b"a");
        }
        base.put(&uuid::Uuid::new_v4().to_string(), "old.png", b"old");

        let evicted = enforce_fifo_in(&base.0, MAX_HISTORY_ITEMS, Duration::ZERO).unwrap();
        assert_eq!(evicted, vec![ids[0].clone()]);
        assert_eq!(
            std::fs::read_dir(&base.0).unwrap().count(),
            MAX_HISTORY_ITEMS
        );
    }

    #[test]
    fn imported_files_outlive_the_received_cache() {
        let base = TempBase::new();
        base.put("cache", "x.bin", b"data");
        let source = base.0.join("cache").join("x.bin");
        let path = import_file_into(&base.0.join("id"), "id", "informe.bin", &source).unwrap();
        std::fs::remove_file(&source).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"data");
    }
}
