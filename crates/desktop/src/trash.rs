//! Every "move a capture to the Recycle Bin" goes through here, so whatever
//! still points at the file lets go of it: the panel's Saved chip and an
//! open preview of it. Before this a trashed shot kept its chip, and a click
//! on it answered "not found".

use std::path::{Path, PathBuf};

use gpui::{App, Entity, Global};

use crate::{controller::AppController, platform::move_to_trash, preview};

struct Panel(Entity<AppController>);

impl Global for Panel {}

/// Called once at startup with the controller the panel listens to.
pub fn install(cx: &mut App, controller: &Entity<AppController>) {
    cx.set_global(Panel(controller.clone()));
}

/// Recycle `path`, then clear the panel's last-saved state and close a
/// preview when they show this file. The clean-up runs deferred, so a caller
/// inside the preview's own update can use it too.
pub fn trash_capture(path: &Path, cx: &mut App) -> anyhow::Result<()> {
    // Resolved while the file still exists; afterwards it cannot be.
    let trashed = resolved(path);
    move_to_trash(path)?;
    cx.defer(move |cx| {
        preview::close_if_showing(&trashed, cx);
        if let Some(Panel(controller)) = cx.try_global::<Panel>() {
            let controller = controller.clone();
            controller.update(cx, |controller, cx| controller.forget_output(trashed, cx));
        }
    });
    Ok(())
}

/// The canonical form of `path`. A file already gone is resolved through
/// its nearest existing folder, so it still matches the form it had before
/// (macOS `/var` is `/private/var`, Windows temp may be an 8.3 short name).
pub fn resolved(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut base = absolute.as_path();
    let mut tail = Vec::new();
    while let Some(parent) = base.parent() {
        tail.push(base.file_name().unwrap_or_default());
        base = parent;
        if let Ok(canonical) = std::fs::canonicalize(base) {
            return tail
                .iter()
                .rev()
                .fold(canonical, |path, part| path.join(part));
        }
    }
    absolute
}

/// Whether two paths name the same file. `trashed` is already resolved; the
/// other may be gone from disk by now, so it is compared by its absolute
/// form, with the `\\?\` prefix and (on Windows) case set aside.
pub fn same_file(trashed: &Path, other: &Path) -> bool {
    fn key(path: &Path) -> String {
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        if cfg!(windows) {
            text.replace('/', "\\").to_lowercase()
        } else {
            text.to_string()
        }
    }
    key(trashed) == key(&resolved(other))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trashed_file_still_matches_the_path_it_was_saved_under() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shot.png");
        std::fs::write(&file, b"x").unwrap();
        let trashed = resolved(&file);
        std::fs::remove_file(&file).unwrap();
        assert!(same_file(&trashed, &file));
        assert!(!same_file(&trashed, &dir.path().join("other.png")));
        #[cfg(windows)]
        assert!(same_file(
            &trashed,
            Path::new(&file.to_string_lossy().to_uppercase())
        ));
    }
}
