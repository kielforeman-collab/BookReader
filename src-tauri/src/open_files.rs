//! Files handed to BookReader by the OS (file associations).
//!
//! Windows/Linux pass the opened file as a command-line argument; macOS
//! delivers it as an `Opened` run event. Both land in [`PendingOpenFiles`]
//! and are drained by the frontend, which imports them through the same
//! path as drag-and-drop. Later opens (app already running) are also
//! pushed to the frontend as an `open-files` event.

use crate::models::BookFormat;
use std::path::Path;
use std::sync::Mutex;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use tauri::{AppHandle, Emitter, Manager};

#[derive(Default)]
pub struct PendingOpenFiles(pub Mutex<Vec<String>>);

fn is_supported_book(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(BookFormat::from_extension)
        .is_some()
}

/// Supported book paths from argv (skips flags and the executable itself).
pub fn book_paths_from_args(args: &[String]) -> Vec<String> {
    args.iter()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .filter(|a| is_supported_book(Path::new(a)))
        .cloned()
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
/// Queue OS-opened files and notify the frontend if it is already up.
pub fn queue_open_files(app: &AppHandle, paths: Vec<String>) {
    let paths: Vec<String> = paths
        .into_iter()
        .filter(|p| is_supported_book(Path::new(p)))
        .collect();
    if paths.is_empty() {
        return;
    }
    if let Some(pending) = app.try_state::<PendingOpenFiles>() {
        if let Ok(mut queue) = pending.0.lock() {
            queue.extend(paths.iter().cloned());
        }
    }
    let _ = app.emit("open-files", paths);
}

/// Drain queued OS-opened files (frontend calls this once on startup).
#[tauri::command]
pub fn take_pending_open_files(pending: tauri::State<'_, PendingOpenFiles>) -> Vec<String> {
    pending
        .0
        .lock()
        .map(|mut queue| std::mem::take(&mut *queue))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_keeps_only_supported_books() {
        let args = vec![
            "BookReader".to_string(),
            "--self-test".to_string(),
            "/books/novel.epub".to_string(),
            "/books/paper.PDF".to_string(),
            "/books/notes.md".to_string(),
            "plainword".to_string(),
        ];
        assert_eq!(
            book_paths_from_args(&args),
            vec!["/books/novel.epub", "/books/paper.PDF"]
        );
    }
}
