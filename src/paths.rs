//! Where the program finds `static`, `vendor`, `tasks`, `backups` and `.env`.

use std::{path::{Path, PathBuf}, sync::OnceLock};

/// An installed copy keeps everything next to the exe. Run through cargo,
/// the exe is under `target`, so the source folder is used instead.
pub fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
        match beside {
            Some(folder) if folder.join("static").is_dir() => folder,
            _ => PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        }
    })
}
