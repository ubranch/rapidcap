//! Every "move a capture to the Recycle Bin" goes through here, so whatever
//! still points at the file lets go of it: the panel's Saved chip and an
//! open preview of it. Before this a trashed shot kept its chip, and a click
//! on it answered "not found".

use std::path::{Path, PathBuf};

use gpui::{App, AppContext as _, Entity, Global, Task};

use crate::{controller::AppController, platform::move_to_trash, preview};

struct Panel(Entity<AppController>);

impl Global for Panel {}

/// Called once at startup with the controller the panel listens to.
pub fn install(cx: &mut App, controller: &Entity<AppController>) {
    cx.set_global(Panel(controller.clone()));
}

/// Recycle `path`, then clear the panel's last-saved state and close a
/// preview when they show this file.
///
/// The UI thread only reads which files the panel and the preview show. The
/// path resolving (`canonicalize`, slow on a network share), the comparison
/// and the Recycle Bin move run on a background task; the UI step after it
/// acts on paths exactly as they were read.
pub fn trash_capture(path: &Path, cx: &mut App) -> Task<anyhow::Result<()>> {
    let path = path.to_path_buf();
    let shown = preview::showing(cx);
    let saved = cx
        .try_global::<Panel>()
        .and_then(|Panel(controller)| controller.read(cx).last_saved().map(Path::to_path_buf));
    let work = cx.background_spawn(async move {
        // Resolved while the file still exists; afterwards it cannot be.
        let trashed = resolved(&path);
        let matches =
            |other: Option<PathBuf>| other.filter(|other| same_file(&trashed, &resolved(other)));
        let (shown, saved) = (matches(shown), matches(saved));
        move_to_trash(&path)?;
        anyhow::Ok::<(Option<PathBuf>, Option<PathBuf>)>((shown, saved))
    });
    cx.spawn(async move |cx| {
        let (shown, saved) = work.await?;
        cx.update(|cx| {
            if let Some(shown) = shown {
                preview::close_if_showing(&shown, cx);
            }
            if let (Some(saved), Some(Panel(controller))) = (saved, cx.try_global::<Panel>()) {
                let controller = controller.clone();
                controller.update(cx, |controller, cx| controller.forget_output(saved, cx));
            }
        });
        Ok(())
    })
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

/// Whether two already-resolved paths name the same file, with the `\\?\`
/// prefix and (on Windows) case set aside. No disk access.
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
    key(trashed) == key(other)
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
        assert!(same_file(&trashed, &resolved(&file)));
        assert!(!same_file(
            &trashed,
            &resolved(&dir.path().join("other.png"))
        ));
        #[cfg(windows)]
        assert!(same_file(
            &trashed,
            &resolved(Path::new(&file.to_string_lossy().to_uppercase()))
        ));
    }
}
