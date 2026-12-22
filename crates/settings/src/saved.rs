//! The saved copy on disk: one file per account in the platform's cache folder
//! (`~/.cache/hallway/` on Linux), readable only by you, written atomically. It holds what
//! the sidebar and the conversations you opened showed (names, the newest 50 messages of each,
//! drafts, people's photos; the pictures in those messages in `pictures/` beside it), so the app opens at once and still shows them offline. Signing out deletes it;
//! `[saved] keep = false` in the settings file turns it off.

use std::path::{Path, PathBuf};

use hallway_automation::Host;
use hallway_engine::saved::SavedCopy;

/// Largest copy read back, in bytes; a bigger file is left alone.
const MAX_BYTES: u64 = 64 << 20;

/// The folder copies live in, when the platform has a cache folder. `HALLWAY_CACHE_DIR`
/// picks another; set to nothing, none is kept.
pub fn folder() -> Option<PathBuf> {
    match std::env::var_os("HALLWAY_CACHE_DIR") {
        Some(d) if d.is_empty() => None,
        Some(d) => Some(PathBuf::from(d)),
        None => craft_settings::paths::cache_dir("hallway"),
    }
}

/// The file for an account: its provider and the person's id, cut to safe characters.
fn file_for(dir: &Path, provider: &str, me: &str) -> PathBuf {
    let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(80).collect::<String>();
    dir.join(format!("account-{}-{}.json", safe(provider), safe(me)))
}

/// The newest copy for `provider` in `dir`, if there is one that reads. Which account is
/// known only once the provider answers, so the copy is picked by provider; with several accounts
/// the most recently saved one shows until the answer replaces it.
pub fn load(dir: &Path, provider: &str) -> Option<SavedCopy> {
    let prefix = format!("account-{}-", provider.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>());
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            (meta.len() <= MAX_BYTES).then_some((meta.modified().ok()?, e.path()))
        })
        .collect();
    found.sort();
    let (_, path) = found.pop()?;
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Largest picture kept or read back, in bytes.
const MAX_PICTURE: u64 = 16 << 20;

/// The folder pictures are kept in, beside the copies.
fn pictures_in(dir: &Path) -> PathBuf {
    dir.join("pictures")
}

/// The file a picture is kept in: its id hashed (FNV-1a, 64 bits), so any id makes a safe name.
fn picture_file(dir: &Path, id: &str) -> PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    pictures_in(dir).join(format!("{h:016x}"))
}

/// Write `bytes` to `path`, readable only by you.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    craft_atomic::atomic_write_with(path, |f| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        std::io::Write::write_all(f, bytes)
    })
}

/// Keep the copy's pictures in `dir`: each written once, and those no copy names any more removed.
fn keep_pictures(dir: &Path, host: &Host, ids: &[hallway_model::ImageId]) -> Result<(), String> {
    let folder = pictures_in(dir);
    let mut make = std::fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        make.mode(0o700);
    }
    make.create(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut keep = std::collections::HashSet::new();
    for id in ids {
        let path = picture_file(dir, id.as_str());
        keep.insert(path.clone());
        if path.exists() {
            continue;
        }
        if let Some(bytes) = host.session.picture_bytes(id) {
            write_private(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    for e in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        if !keep.contains(&e.path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(())
}

/// The pictures kept for `ids` in `dir`, those that are there and not too large.
pub fn load_pictures(dir: &Path, ids: &[hallway_model::ImageId]) -> Vec<(hallway_model::ImageId, Vec<u8>)> {
    ids.iter()
        .filter_map(|id| {
            let path = picture_file(dir, id.as_str());
            let meta = std::fs::metadata(&path).ok()?;
            (meta.len() <= MAX_PICTURE).then_some(())?;
            Some((id.clone(), std::fs::read(&path).ok()?))
        })
        .collect()
}

/// Write `host`'s copy into `dir`.
///
/// # Errors
/// When the folder or file can't be written.
pub fn save(dir: &Path, host: &Host) -> Result<(), String> {
    let Some(copy) = host.session.saved_copy() else { return Ok(()) };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = file_for(dir, &copy.provider, copy.me.as_str());
    let bytes = serde_json::to_vec(&copy).map_err(|e| e.to_string())?;
    write_private(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    keep_pictures(dir, host, &copy.pictures)
}

/// The copy for a specific `me` id under `provider` if known; otherwise, when `allow_newest` is
/// true (legacy single-account fallback), the newest copy for `provider`.
pub fn load_for(dir: &Path, provider: &str, me: Option<&str>, allow_newest: bool) -> Option<SavedCopy> {
    if let Some(id) = me.filter(|s| !s.is_empty()) {
        let path = file_for(dir, provider, id);
        let meta = std::fs::metadata(&path).ok()?;
        if meta.len() > MAX_BYTES {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        return serde_json::from_slice(&bytes).ok();
    }
    if allow_newest { load(dir, provider) } else { None }
}

/// Delete the saved copy for one account (`provider`, `me`), leaving other accounts' copies intact,
/// and prune any cached pictures no remaining saved copy references (removing `pictures/` entirely
/// when no saved copies remain).
///
/// # Errors
/// When the file or unreferenced pictures can't be deleted.
pub fn forget_one(dir: &Path, provider: &str, me: &str) -> Result<bool, String> {
    let path = file_for(dir, provider, me);
    let mut first_err: Option<String> = None;
    let removed = if path.exists() {
        match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(err) => {
                first_err = Some(format!("{}: {err}", path.display()));
                false
            }
        }
    } else {
        false
    };
    if let Err(err) = prune_pictures(dir)
        && first_err.is_none()
    {
        first_err = Some(err);
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(removed),
    }
}

/// Remove cached picture files not referenced by any remaining `account-*.json` copy in `dir`, or
/// remove the entire `pictures/` directory when no account copies remain.
fn prune_pictures(dir: &Path) -> Result<(), String> {
    let pictures = pictures_in(dir);
    if !pictures.exists() {
        return Ok(());
    }
    let remaining: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("account-"))
        .map(|e| e.path())
        .collect();
    if remaining.is_empty() {
        return std::fs::remove_dir_all(&pictures).map_err(|err| format!("{}: {err}", pictures.display()));
    }
    #[derive(serde::Deserialize)]
    struct CopyPictures {
        #[serde(default)]
        pictures: Vec<hallway_model::ImageId>,
    }
    let mut keep = std::collections::HashSet::new();
    for copy_path in remaining {
        let Ok(meta) = std::fs::metadata(&copy_path) else { return Ok(()) };
        if meta.len() > MAX_BYTES {
            return Ok(());
        }
        let Ok(bytes) = std::fs::read(&copy_path) else { return Ok(()) };
        let Ok(copy) = serde_json::from_slice::<CopyPictures>(&bytes) else { return Ok(()) };
        for id in &copy.pictures {
            keep.insert(picture_file(dir, id.as_str()));
        }
    }
    let mut first_err: Option<String> = None;
    for entry in std::fs::read_dir(&pictures).into_iter().flatten().flatten() {
        let p = entry.path();
        if !keep.contains(&p)
            && let Err(err) = std::fs::remove_file(&p)
            && first_err.is_none()
        {
            first_err = Some(format!("{}: {err}", p.display()));
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Delete every saved copy and the pictures kept with them (signing out).
///
/// # Errors
/// When one can't be deleted.
pub fn forget(dir: &Path) -> Result<usize, String> {
    let mut n = 0;
    let mut first_err: Option<String> = None;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("account-") {
            match std::fs::remove_file(e.path()) {
                Ok(()) => n += 1,
                Err(err) if first_err.is_none() => first_err = Some(format!("{}: {err}", e.path().display())),
                Err(_) => {}
            }
        }
    }
    let pictures = pictures_in(dir);
    if pictures.exists()
        && let Err(err) = std::fs::remove_dir_all(&pictures)
        && first_err.is_none()
    {
        first_err = Some(format!("{}: {err}", pictures.display()));
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(n),
    }
}

#[cfg(test)]
mod tests {
    use super::{file_for, forget_one, picture_file, pictures_in};

    #[test]
    fn forget_one_prunes_unreferenced_pictures_and_deletes_folder_when_last_copy_goes() {
        let dir = std::env::temp_dir().join(format!("hallway-saved-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(pictures_in(&dir)).unwrap();

        let copy_a = file_for(&dir, "graph", "user-a");
        let copy_b = file_for(&dir, "graph", "user-b");
        let json_for = |me: &str, pic: &str| {
            serde_json::json!({
                "version": 1,
                "saved": "2026-11-24T15:00:00Z",
                "provider": "graph",
                "me": me,
                "pictures": [pic]
            })
            .to_string()
        };
        std::fs::write(&copy_a, json_for("user-a", "pic-a")).unwrap();
        std::fs::write(&copy_b, json_for("user-b", "pic-b")).unwrap();
        let pic_a = picture_file(&dir, "pic-a");
        let pic_b = picture_file(&dir, "pic-b");
        std::fs::write(&pic_a, b"aaa").unwrap();
        std::fs::write(&pic_b, b"bbb").unwrap();

        assert!(forget_one(&dir, "graph", "user-a").unwrap());
        assert!(!copy_a.exists());
        assert!(!pic_a.exists(), "signed-out account's picture must be pruned");
        assert!(pic_b.exists(), "other account's picture stays while its copy remains");

        assert!(forget_one(&dir, "graph", "user-b").unwrap());
        assert!(!pictures_in(&dir).exists(), "pictures/ dir removed when no account copies remain");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
