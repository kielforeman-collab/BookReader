//! BookReader Tauri application wiring, custom protocol, and backend services.

mod commands;
mod documents;
mod downloader;
mod exporter;
mod media_keys;
mod models;
mod open_files;
mod paths;
pub mod self_test;
mod sleep_timer;
mod storage;
mod text_pipeline;
mod tts;
mod updater;
mod voices;
mod window_state;

use commands::AppState;
use downloader::DownloadManager;
use exporter::ExportManager;
use media_keys::MediaKeysBridge;
use paths::AppPaths;
use sleep_timer::SleepTimer;
use std::sync::{Arc, OnceLock};
use storage::Storage;
use tauri::Manager;
use tts::TtsController;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .try_init();

    let downloader = Arc::new(DownloadManager::new().expect("Failed to initialize downloader"));
    let media_ctx: Arc<OnceLock<(AppPaths, Arc<Storage>)>> = Arc::new(OnceLock::new());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let paths = AppPaths::init().expect("Failed to initialize BookReader folders");
        let storage = Arc::new(Storage::load(paths.clone()).expect("Failed to initialize storage"));
        let _ = media_ctx.set((paths, storage));
    }

    let media_ctx_for_protocol = Arc::clone(&media_ctx);
    let media_ctx_for_setup = Arc::clone(&media_ctx);

    let pending_open_files = open_files::PendingOpenFiles::default();
    if let Ok(mut queue) = pending_open_files.0.lock() {
        queue.extend(open_files::book_paths_from_args(
            &std::env::args().collect::<Vec<_>>(),
        ));
    }

    tauri::Builder::default()
        .manage(pending_open_files)
        .plugin(tauri_plugin_dialog::init())
        .register_asynchronous_uri_scheme_protocol("bookmedia", move |_ctx, request, responder| {
            let media_ctx = Arc::clone(&media_ctx_for_protocol);
            tauri::async_runtime::spawn_blocking(move || {
                let response = if let Some((paths, storage)) = media_ctx.get() {
                    documents::handle_media_request(paths, storage, &request)
                } else {
                    tauri::http::Response::builder()
                        .status(tauri::http::StatusCode::SERVICE_UNAVAILABLE)
                        .body(b"Storage initializing".to_vec())
                        .unwrap()
                };
                responder.respond(response);
            });
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let storage = if let Some((_, existing)) = media_ctx_for_setup.get() {
                Arc::clone(existing)
            } else {
                #[cfg(any(target_os = "android", target_os = "ios"))]
                let paths = {
                    let app_data_dir = app
                        .path()
                        .app_data_dir()
                        .map_err(|e| format!("Failed resolving mobile app_data_dir: {e}"))?;
                    AppPaths::init_mobile(app_data_dir)?
                };
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let paths = AppPaths::init()?;
                let st = Arc::new(Storage::load(paths.clone())?);
                let _ = media_ctx_for_setup.set((paths, Arc::clone(&st)));
                st
            };

            let tts = TtsController::start(handle.clone(), Arc::clone(&storage))
                .expect("Failed starting TTS controller");
            let exporter = Arc::new(ExportManager::new(
                Arc::clone(&storage),
                Arc::clone(tts.engine()),
            ));
            let media_keys = Arc::new(MediaKeysBridge::init(
                &handle,
                Arc::clone(&tts),
                storage.paths().covers_dir.clone(),
            ));
            media_keys::sync_android_audio_focus_policy(storage.settings().audio_interruptions);
            tts.attach_media_keys(Arc::clone(&media_keys));
            let sleep_timer = SleepTimer::start(handle.clone(), Arc::clone(&storage), Arc::clone(&tts));

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Some(main_window) = app.get_webview_window("main") {
                window_state::init_window_state(main_window, Arc::clone(&storage));
            }

            app.manage(AppState {
                storage,
                downloader,
                tts,
                exporter,
                media_keys,
                sleep_timer,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap,
            commands::get_qwen_model_status,
            commands::set_qwen_model_variant,
            commands::download_qwen_model,
            commands::probe_clone_audio,
            commands::preview_clone_slice,
            commands::create_cloned_voice,
            commands::delete_cloned_voice,
            commands::download_model,
            commands::download_language_model,
            commands::set_tts_language,
            commands::download_voice,
            commands::download_all_voices,
            commands::list_voices,
            commands::update_settings,
            commands::select_voice,
            commands::save_pronunciation_rules,
            commands::save_ignore_rules,
            commands::validate_rule_regex,
            commands::export_rules_json,
            commands::import_rules_json,
            commands::import_book_file,
            commands::import_book_bytes,
            commands::import_book_paths,
            commands::save_book_cover,
            commands::ensure_epub_covers,
            commands::open_book,
            commands::set_pdf_sentences,
            commands::update_pdf_margins,
            commands::save_reading_progress,
            commands::add_bookmark,
            commands::remove_bookmark,
            commands::delete_book,
            commands::delete_books,
            commands::clear_library,
            commands::create_folder,
            commands::rename_folder,
            commands::delete_folder,
            commands::move_books_to_folder,
            commands::tts_play_from,
            commands::tts_toggle_play_pause,
            commands::tts_pause,
            commands::tts_step_sentence,
            commands::get_tts_state,
            commands::tts_preview_text,
            commands::start_audio_export,
            commands::cancel_audio_export,
            commands::get_export_progress,
            commands::set_sleep_timer,
            commands::open_folder_in_explorer,
            commands::check_for_updates,
            commands::open_external_url,
            open_files::take_pending_open_files,
        ])
        .build(tauri::generate_context!())
        .expect("Error while building BookReader")
        .run(|app, event| {
            // macOS delivers file-association opens as URL events.
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let tauri::RunEvent::Opened { urls } = event {
                let paths = urls
                    .iter()
                    .filter_map(|u| u.to_file_path().ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                open_files::queue_open_files(app, paths);
            }
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            let _ = (app, event);
        });
}
