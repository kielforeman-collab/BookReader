//! Unified document importer, parser dispatcher, and `bookmedia` protocol asset handler.

pub mod docx;
pub mod epub;
pub mod sentence_split;
pub mod txt;

use crate::models::{BookFormat, BookMeta, DocumentPayload};
use crate::paths::AppPaths;
use crate::storage::{Storage, now_unix_secs};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tauri::http::{Request, Response, StatusCode, header};
use zip::ZipArchive;

/// Returns the platform-appropriate custom protocol base URL (`http://bookmedia.localhost` on Windows
/// and Android WebView, `bookmedia://localhost` on macOS/Linux WKWebView).
pub fn media_base_url() -> &'static str {
    #[cfg(any(target_os = "windows", target_os = "android"))]
    {
        "http://bookmedia.localhost"
    }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    {
        "bookmedia://localhost"
    }
}

/// Generates a WebView-compatible custom protocol URL for book files and embedded images.
pub fn media_url(kind: &str, book_id: &str, rel_path: &str) -> String {
    let clean = rel_path.trim_start_matches('/');
    let encoded = percent_encode_path(clean);
    format!("{}/{kind}/{book_id}/{encoded}", media_base_url())
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b == b'/' || b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn register_imported_book<F>(original_filename: &str, write_dest: F, storage: &Storage) -> Result<BookMeta, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let ext = Path::new(original_filename)
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| "Selected file has no extension".to_string())?;
    let format = BookFormat::from_extension(ext)
        .ok_or_else(|| format!("Unsupported format '.{ext}'. Supported: PDF, EPUB, DOCX, TXT"))?;

    let fallback_title = Path::new(original_filename)
        .file_stem()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled Book")
        .to_string();

    let id = uuid::Uuid::new_v4().to_string();
    let stored_filename = format!("{id}.{}", format.as_ext());
    let dest = storage.paths().book_path(&stored_filename)?;
    write_dest(&dest)?;

    let settings = storage.settings();
    let now = now_unix_secs();
    let mut book = BookMeta {
        id,
        title: if format == BookFormat::Pdf {
            fallback_title.clone()
        } else {
            String::new()
        },
        format,
        stored_filename,
        original_filename: original_filename.to_string(),
        added_at: now,
        last_opened_at: now,
        current_sentence_idx: 0,
        current_page: 1,
        scroll_y: 0.0,
        total_sentences: 0,
        total_words: 0,
        pdf_header_ignore_pct: settings.default_pdf_header_ignore_pct,
        pdf_footer_ignore_pct: settings.default_pdf_footer_ignore_pct,
        bookmarks: Vec::new(),
        cover_filename: None,
        folder_id: None,
    };

    // For EPUB/DOCX/TXT, parse immediately to populate metadata (title, sentence & word counts)
    if book.format != BookFormat::Pdf
        && let Ok(parsed) = load_non_pdf_document(&dest, book.clone())
    {
        book = parsed.book;
    }
    if book.title.trim().is_empty() {
        book.title = fallback_title;
    }

    extract_and_cache_book_cover(&mut book, storage.paths());

    storage.upsert_book(book)
}

const MAX_UPLOADED_COVER_BYTES: usize = 4 * 1024 * 1024;

fn write_cover_bytes_atomically(
    paths: &AppPaths,
    cover_filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let dest = paths.cover_path(cover_filename)?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating covers directory: {e}"))?;
    }

    let tmp = dest.with_file_name(format!("{cover_filename}.{}.tmp", uuid::Uuid::new_v4()));
    if let Err(e) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed writing cover image: {e}"));
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed finalizing cover image: {e}"));
    }
    Ok(dest)
}

/// Validates and atomically caches uploaded cover image bytes (used for PDF Page 1 covers).
pub fn save_book_cover_bytes(
    book: &mut BookMeta,
    bytes: &[u8],
    paths: &AppPaths,
) -> Result<PathBuf, String> {
    if bytes.is_empty() {
        return Err("Cover image payload is empty".to_string());
    }
    if bytes.len() > MAX_UPLOADED_COVER_BYTES {
        return Err("Cover image exceeds 4 MB limit".to_string());
    }
    let ext = epub::detect_raster_ext(bytes)
        .ok_or_else(|| "Unsupported or invalid cover image format".to_string())?;

    let cover_filename = format!("{}.{ext}", book.id);
    let dest = write_cover_bytes_atomically(paths, &cover_filename, bytes)?;

    if let Some(ref prev) = book.cover_filename
        && prev != &cover_filename
        && let Ok(prev_path) = paths.cover_path(prev)
    {
        let _ = fs::remove_file(prev_path);
    }

    book.cover_filename = Some(cover_filename);
    Ok(dest)
}

/// Extracts and caches an embedded cover image into `BookReader_Data/covers/` if not already cached.
pub fn extract_and_cache_book_cover(book: &mut BookMeta, paths: &AppPaths) -> Option<PathBuf> {
    if let Some(ref existing) = book.cover_filename
        && let Ok(existing_path) = paths.cover_path(existing)
        && fs::metadata(&existing_path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
    {
        return Some(existing_path);
    }

    if book.format != BookFormat::Epub {
        return None;
    }

    let book_file = paths.book_path(&book.stored_filename).ok()?;
    let (bytes, ext) = epub::extract_epub_cover(&book_file)?;
    let cover_filename = format!("{}.{ext}", book.id);
    let dest = write_cover_bytes_atomically(paths, &cover_filename, &bytes).ok()?;
    book.cover_filename = Some(cover_filename);
    Some(dest)
}

/// Copies an external book into `BookReader_Data/books/` and registers it in `library.json`.
pub fn import_book(source_path: &Path, storage: &Storage) -> Result<BookMeta, String> {
    let original_filename = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("book")
        .to_string();
    register_imported_book(
        &original_filename,
        |dest| {
            fs::copy(source_path, dest)
                .map(|_| ())
                .map_err(|e| format!("Failed copying book to {}: {e}", dest.display()))
        },
        storage,
    )
}

/// Writes an uploaded/picked book's raw bytes into `BookReader_Data/books/` (for Android `content://` pickers).
pub fn import_book_bytes(
    original_filename: &str,
    bytes: &[u8],
    storage: &Storage,
) -> Result<BookMeta, String> {
    register_imported_book(
        original_filename,
        |dest| {
            fs::write(dest, bytes)
                .map_err(|e| format!("Failed writing book to {}: {e}", dest.display()))
        },
        storage,
    )
}

pub const MAX_DROP_DIR_DEPTH: usize = 8;
pub const MAX_DROP_IMPORT_FILES: usize = 200;

/// Result of expanding dropped file/folder paths into supported book files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpandedDropPaths {
    pub book_files: Vec<PathBuf>,
    pub skipped_unsupported: usize,
    pub truncated: bool,
}

fn is_supported_book_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(BookFormat::from_extension)
        .is_some()
}

fn is_ignored_drop_entry(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("__MACOSX")
}

fn try_push_drop_book(
    path: &Path,
    seen: &mut HashSet<PathBuf>,
    out: &mut ExpandedDropPaths,
    max_files: usize,
) -> bool {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if seen.contains(&canonical) {
        return true;
    }
    if out.book_files.len() >= max_files {
        out.truncated = true;
        return false;
    }
    seen.insert(canonical);
    out.book_files.push(path.to_path_buf());
    true
}

fn collect_books_from_dir(
    dir: &Path,
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    out: &mut ExpandedDropPaths,
    max_files: usize,
) -> bool {
    if depth > MAX_DROP_DIR_DEPTH || out.truncated {
        return false;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return false;
    };
    let mut entries: Vec<(String, PathBuf)> = read_dir
        .filter_map(|res| res.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_ignored_drop_entry(&name) {
                return None;
            }
            Some((name.to_ascii_lowercase(), entry.path()))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut found_any_supported = false;
    for (_, path) in entries {
        if out.truncated {
            break;
        }
        let Ok(sym_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if sym_meta.is_symlink() {
            // Never recurse into symlinked directories; allow symlinks to regular book files.
            if let Ok(target_meta) = fs::metadata(&path)
                && target_meta.is_file()
                && is_supported_book_file(&path)
            {
                found_any_supported = true;
                if !try_push_drop_book(&path, seen, out, max_files) {
                    break;
                }
            }
            continue;
        }
        if sym_meta.is_dir() {
            if collect_books_from_dir(&path, depth + 1, seen, out, max_files) {
                found_any_supported = true;
            }
        } else if sym_meta.is_file() && is_supported_book_file(&path) {
            found_any_supported = true;
            if !try_push_drop_book(&path, seen, out, max_files) {
                break;
            }
        }
    }
    found_any_supported
}

pub(crate) fn expand_dropped_book_paths_with_limit(
    raw_paths: &[String],
    max_files: usize,
) -> ExpandedDropPaths {
    let mut out = ExpandedDropPaths::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for raw in raw_paths {
        if out.truncated {
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        let Ok(sym_meta) = fs::symlink_metadata(&path) else {
            out.skipped_unsupported += 1;
            continue;
        };

        if sym_meta.is_symlink() {
            let Ok(target_meta) = fs::metadata(&path) else {
                out.skipped_unsupported += 1;
                continue;
            };
            if target_meta.is_file() && is_supported_book_file(&path) {
                try_push_drop_book(&path, &mut seen, &mut out, max_files);
            } else {
                // Do not recurse into symlinked top-level directories or unsupported symlink targets.
                out.skipped_unsupported += 1;
            }
            continue;
        }

        if sym_meta.is_dir() {
            let found_supported =
                collect_books_from_dir(&path, 0, &mut seen, &mut out, max_files);
            if !found_supported && !out.truncated {
                out.skipped_unsupported += 1;
            }
        } else if sym_meta.is_file() {
            if is_supported_book_file(&path) {
                try_push_drop_book(&path, &mut seen, &mut out, max_files);
            } else {
                out.skipped_unsupported += 1;
            }
        } else {
            out.skipped_unsupported += 1;
        }
    }

    out
}

/// Expands dropped desktop file and folder paths into deduplicated supported book files.
pub fn expand_dropped_book_paths(raw_paths: &[String]) -> ExpandedDropPaths {
    expand_dropped_book_paths_with_limit(raw_paths, MAX_DROP_IMPORT_FILES)
}

/// Parses an EPUB, DOCX, or TXT document from disk into HTML + sentences + TOC.
pub fn load_non_pdf_document(path: &Path, book: BookMeta) -> Result<DocumentPayload, String> {
    match book.format {
        BookFormat::Txt => txt::parse_txt(path, book),
        BookFormat::Docx => docx::parse_docx(path, book),
        BookFormat::Epub => epub::parse_epub(path, book),
        BookFormat::Pdf => Err("PDF documents are rendered directly in the viewer".to_string()),
    }
}

/// Serves `bookmedia` custom protocol requests for PDFs (with HTTP Range support) and embedded EPUB/DOCX images.
pub fn handle_media_request(
    paths: &AppPaths,
    storage: &Storage,
    request: &Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    if request.method() == tauri::http::Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
            .header(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "Range, Content-Type, Accept, Origin",
            )
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Accept-Ranges, Content-Length, Content-Range",
            )
            .body(Vec::new())
            .unwrap();
    }

    let uri_path = request.uri().path().trim_start_matches('/');
    let mut parts = uri_path.splitn(3, '/');
    let kind = parts.next().unwrap_or("");
    let book_id = parts.next().unwrap_or("");
    let inner_path = parts.next().unwrap_or("");

    let Some(book) = storage.get_book(book_id) else {
        return error_response(StatusCode::NOT_FOUND, "Book not found");
    };

    if kind == "cover" {
        let Some(ref cover_name) = book.cover_filename else {
            return error_response(StatusCode::NOT_FOUND, "Book has no cover");
        };
        if !inner_path.is_empty() && percent_decode_path(inner_path) != *cover_name {
            return error_response(StatusCode::NOT_FOUND, "Cover not found");
        }
        let Ok(cover_path) = paths.cover_path(cover_name) else {
            return error_response(StatusCode::BAD_REQUEST, "Invalid cover path");
        };
        return serve_cover_file(&cover_path, request);
    }

    let Ok(file_path) = paths.book_path(&book.stored_filename) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid book path");
    };

    match kind {
        "book" => serve_file_with_ranges(&file_path, request),
        "epub" | "docx" => serve_zip_entry(&file_path, inner_path),
        _ => error_response(StatusCode::NOT_FOUND, "Unknown media kind"),
    }
}

fn serve_cover_file(path: &Path, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Ok(meta) = fs::metadata(path) else {
        return error_response(StatusCode::NOT_FOUND, "Cover file missing");
    };
    if !meta.is_file() {
        return error_response(StatusCode::NOT_FOUND, "Cover file missing");
    }
    let total_len = meta.len();
    let mime = guess_mime(path.to_str().unwrap_or(""));
    let is_head = request.method() == tauri::http::Method::HEAD;
    let buf = if is_head {
        Vec::new()
    } else {
        match fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Read error"),
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, total_len.to_string())
        .header(header::CACHE_CONTROL, "max-age=3600")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(buf)
        .unwrap()
}

fn serve_file_with_ranges(path: &Path, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let Ok(mut file) = File::open(path) else {
        return error_response(StatusCode::NOT_FOUND, "Book file missing");
    };
    let Ok(meta) = file.metadata() else {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Metadata error");
    };
    let total_len = meta.len();
    let mime = guess_mime(path.to_str().unwrap_or(""));
    let is_head = request.method() == tauri::http::Method::HEAD;

    if let Some(range_hdr) = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_byte_range(range_hdr, total_len)
    {
        let chunk_len = (end - start + 1) as usize;
        let buf = if is_head {
            Vec::new()
        } else {
            let mut b = vec![0u8; chunk_len];
            if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut b).is_err() {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Read error");
            }
            b
        };
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, chunk_len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_len}"),
            )
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Accept-Ranges, Content-Length, Content-Range",
            )
            .body(buf)
            .unwrap();
    }

    let buf = if is_head {
        Vec::new()
    } else {
        let mut b = Vec::with_capacity(total_len as usize);
        if file.read_to_end(&mut b).is_err() {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Read error");
        }
        b
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total_len.to_string())
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Accept-Ranges, Content-Length, Content-Range",
        )
        .body(buf)
        .unwrap()
}

fn serve_zip_entry(zip_path: &Path, entry_path: &str) -> Response<Vec<u8>> {
    const MAX_ZIP_MEDIA_BYTES: usize = 64 * 1024 * 1024;
    let Ok(file) = File::open(zip_path) else {
        return error_response(StatusCode::NOT_FOUND, "Archive missing");
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Invalid archive");
    };
    let decoded = percent_decode_path(entry_path);
    let Ok(entry) = archive.by_name(&decoded) else {
        return error_response(StatusCode::NOT_FOUND, "Embedded image not found");
    };
    let mut buf = Vec::new();
    if entry
        .take((MAX_ZIP_MEDIA_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Failed reading image");
    }
    if buf.len() > MAX_ZIP_MEDIA_BYTES {
        return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Embedded asset too large");
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, guess_mime(&decoded))
        .header(header::CACHE_CONTROL, "max-age=3600")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(buf)
        .unwrap()
}

fn parse_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.trim().is_empty() {
        total - 1
    } else {
        end_s.trim().parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

fn percent_decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn guess_mime(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

fn error_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(msg.as_bytes().to_vec())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn parses_txt_docx_and_epub_with_images() {
        let root = std::env::temp_dir().join(format!("bookreader_doc_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        // 1. TXT
        let txt_path = root.join("sample.txt");
        fs::write(&txt_path, "Chapter 1\n\nFirst line. Second line.\n\nThird line!").unwrap();
        let txt_doc = txt::parse_txt(&txt_path, BookMeta::default()).unwrap();
        assert_eq!(txt_doc.toc.len(), 1);
        assert_eq!(txt_doc.sentences.len(), 4);

        // 2. Synthetic DOCX with Heading1 + inline image
        let docx_path = root.join("sample.docx");
        {
            let f = File::create(&docx_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("word/_rels/document.xml.rels", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
                    <Relationship Id="rId1" Target="media/pic.png"/>
                </Relationships>"#,
            )
            .unwrap();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                  <w:body>
                    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Intro</w:t></w:r></w:p>
                    <w:p><w:r><a:blip r:embed="rId1"/><w:t>Hello Word.</w:t></w:r></w:p>
                  </w:body>
                </w:document>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let mut docx_meta = BookMeta::default();
        docx_meta.id = "b1".into();
        docx_meta.format = BookFormat::Docx;
        let docx_doc = docx::parse_docx(&docx_path, docx_meta).unwrap();
        assert_eq!(docx_doc.toc.len(), 1);
        assert_eq!(docx_doc.sentences.len(), 2);
        assert!(docx_doc.html_chapters[0].html.contains("word/media/pic.png"));
        assert!(docx_doc.html_chapters[0].html.contains(r#"loading="lazy" decoding="async""#));

        // 3. Synthetic EPUB with spine + image
        let epub_path = root.join("sample.epub");
        {
            let f = File::create(&epub_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("META-INF/container.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ).unwrap();
            zw.start_file("OEBPS/content.opf", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>EPUB Book</dc:title></metadata><manifest><item id="c1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ).unwrap();
            zw.start_file("OEBPS/Text/ch1.xhtml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Ch One</h1><img src="../Images/hero.png"/><p>First epub sentence. Second epub sentence.</p></body></html>"#,
            ).unwrap();
            zw.finish().unwrap();
        }
        let mut epub_meta = BookMeta::default();
        epub_meta.id = "b2".into();
        epub_meta.format = BookFormat::Epub;
        let epub_doc = epub::parse_epub(&epub_path, epub_meta).unwrap();
        assert_eq!(epub_doc.book.title, "EPUB Book");
        assert_eq!(epub_doc.sentences.len(), 3);
        assert!(epub_doc.html_chapters[0].html.contains("OEBPS/Images/hero.png"));
        assert!(epub_doc.html_chapters[0].html.contains(r#"loading="lazy" decoding="async""#));

        // 4. EPUB chapter with DOCTYPE, HTML named entities (&nbsp;, &mdash;, &ldquo;, &rdquo;), and unknown &custom; entity
        let epub_entities_path = root.join("entities.epub");
        {
            let f = File::create(&epub_entities_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("META-INF/container.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ).unwrap();
            zw.start_file("content.opf", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Entity Book</dc:title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ).unwrap();
            zw.start_file("ch1.xhtml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd"><html xmlns="http://www.w3.org/1999/xhtml"><body><p>&ldquo;Wait&mdash;what?&rdquo;&nbsp;She smiled &custom; ran.</p></body></html>"#,
            ).unwrap();
            zw.finish().unwrap();
        }
        let mut ent_meta = BookMeta::default();
        ent_meta.id = "b3".into();
        ent_meta.format = BookFormat::Epub;
        let ent_doc = epub::parse_epub(&epub_entities_path, ent_meta).unwrap();
        assert_eq!(ent_doc.sentences.len(), 2);
        assert!(ent_doc.sentences[0].text.contains("Wait—what?"));
        assert!(ent_doc.sentences[1].text.contains("She smiled &custom; ran."));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bookmedia_protocol_handles_options_ranges_zip_images_and_404() {
        let root =
            std::env::temp_dir().join(format!("bookreader_media_test_{}", uuid::Uuid::new_v4()));
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths.clone()).unwrap();

        let pdf_src = root.join("sample.pdf");
        fs::write(&pdf_src, b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n").unwrap();
        let book = import_book(&pdf_src, &storage).unwrap();

        // OPTIONS preflight
        let opts_req = Request::builder()
            .method(tauri::http::Method::OPTIONS)
            .uri(format!("{}/book/{}", media_base_url(), book.id))
            .body(Vec::new())
            .unwrap();
        let opts_resp = handle_media_request(&paths, &storage, &opts_req);
        assert_eq!(opts_resp.status(), StatusCode::NO_CONTENT);
        assert!(opts_resp.headers().contains_key(header::ACCESS_CONTROL_EXPOSE_HEADERS));

        // Partial byte range (used by PDF.js streaming)
        let range_req = Request::builder()
            .method(tauri::http::Method::GET)
            .uri(format!("{}/book/{}", media_base_url(), book.id))
            .header(header::RANGE, "bytes=0-7")
            .body(Vec::new())
            .unwrap();
        let range_resp = handle_media_request(&paths, &storage, &range_req);
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(range_resp.body(), b"%PDF-1.4");
        assert!(range_resp.headers().contains_key(header::CONTENT_RANGE));

        // HEAD request
        let head_req = Request::builder()
            .method(tauri::http::Method::HEAD)
            .uri(format!("{}/book/{}", media_base_url(), book.id))
            .body(Vec::new())
            .unwrap();
        let head_resp = handle_media_request(&paths, &storage, &head_req);
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert!(head_resp.body().is_empty());

        // Missing book returns 404
        let missing_req = Request::builder()
            .method(tauri::http::Method::GET)
            .uri(format!("{}/book/does-not-exist", media_base_url()))
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_media_request(&paths, &storage, &missing_req).status(),
            StatusCode::NOT_FOUND
        );

        let _ = fs::remove_dir_all(root);
    }

    fn write_test_epub(path: &Path, opf_xml: &str, files: &[(&str, &[u8])]) {
        let f = File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("META-INF/container.xml", opts).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zw.start_file("OEBPS/content.opf", opts).unwrap();
        zw.write_all(opf_xml.as_bytes()).unwrap();
        for (name, bytes) in files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    #[test]
    fn extracts_and_caches_epub_covers_across_formats_and_fallbacks() {
        let root =
            std::env::temp_dir().join(format!("bookreader_cover_test_{}", uuid::Uuid::new_v4()));
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths.clone()).unwrap();

        let png_bytes = b"\x89PNG\r\n\x1a\nFAKEPNGDATA";
        let jpg_bytes = b"\xFF\xD8\xFF\xE0FAKEJPGDATA";
        let gif_bytes = b"GIF89aFAKEGIF";
        let webp_bytes = b"RIFF\x10\x00\x00\x00WEBPVP8 ";

        // 1. EPUB 3 properties="cover-image" + import caching + lazy upgrade extraction
        let epub3 = root.join("epub3.epub");
        write_test_epub(
            &epub3,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf/3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>EPUB3</dc:title></metadata><manifest><item id="ci" href="Images/Cover Image.png" media-type="image/png" properties="cover-image"/><item id="c1" href="Text/c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            &[
                ("OEBPS/Images/Cover Image.png", png_bytes),
                (
                    "OEBPS/Text/c1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Hello.</p></body></html>"#,
                ),
            ],
        );
        let (bytes3, ext3) = epub::extract_epub_cover(&epub3).unwrap();
        assert_eq!(ext3, "png");
        assert_eq!(bytes3, png_bytes);

        let mut imported = import_book(&epub3, &storage).unwrap();
        let cover_fname = imported.cover_filename.clone().unwrap();
        let cached_path = paths.cover_path(&cover_fname).unwrap();
        assert!(cached_path.is_file());
        assert_eq!(fs::read(&cached_path).unwrap(), png_bytes);

        // Simulate a book imported before cover extraction existed (cover_filename = None)
        fs::remove_file(&cached_path).unwrap();
        imported.cover_filename = None;
        let lazy_path = extract_and_cache_book_cover(&mut imported, &paths).unwrap();
        assert_eq!(imported.cover_filename.as_deref(), Some(cover_fname.as_str()));
        assert_eq!(fs::read(&lazy_path).unwrap(), png_bytes);

        // 2. EPUB 2 <meta name="cover" content="cover-id"/>
        let epub2_meta = root.join("epub2_meta.epub");
        write_test_epub(
            &epub2_meta,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>EPUB2</dc:title><meta name="cover" content="cover-art"/></metadata><manifest><item id="cover-art" href="cover.jpg" media-type="image/jpeg"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            &[(
                "OEBPS/cover.jpg",
                jpg_bytes,
            )],
        );
        let (bytes2, ext2) = epub::extract_epub_cover(&epub2_meta).unwrap();
        assert_eq!(ext2, "jpg");
        assert_eq!(bytes2, jpg_bytes);

        // 3. EPUB 2 <meta name="cover"> pointing to XHTML wrapper with SVG <image xlink:href="..."/>
        let epub2_svg = root.join("epub2_svg.epub");
        write_test_epub(
            &epub2_svg,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata><meta name="cover" content="cover-page"/></metadata><manifest><item id="cover-page" href="titlepage.xhtml" media-type="application/xhtml+xml"/><item id="img1" href="art.gif" media-type="image/gif"/></manifest><spine><itemref idref="cover-page"/></spine></package>"#,
            &[
                (
                    "OEBPS/titlepage.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body xmlns:xlink="http://www.w3.org/1999/xlink"><svg><image xlink:href="art.gif"/></svg></body></html>"#,
                ),
                ("OEBPS/art.gif", gif_bytes),
            ],
        );
        let (bytes_svg, ext_svg) = epub::extract_epub_cover(&epub2_svg).unwrap();
        assert_eq!(ext_svg, "gif");
        assert_eq!(bytes_svg, gif_bytes);

        // 4. EPUB 2 <guide><reference type="cover" href="..."/>
        let epub_guide = root.join("epub_guide.epub");
        write_test_epub(
            &epub_guide,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata/><manifest><item id="c1" href="p1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine><guide><reference type="cover" href="p1.xhtml"/></guide></package>"#,
            &[
                (
                    "OEBPS/p1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><img src="pic.png"/></body></html>"#,
                ),
                ("OEBPS/pic.png", png_bytes),
            ],
        );
        let (bytes_guide, ext_guide) = epub::extract_epub_cover(&epub_guide).unwrap();
        assert_eq!(ext_guide, "png");
        assert_eq!(bytes_guide, png_bytes);

        // 5. First-spine cover page fallback (WebP)
        let epub_spine = root.join("epub_spine.epub");
        write_test_epub(
            &epub_spine,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata/><manifest><item id="p1" href="front.xhtml" media-type="application/xhtml+xml"/><item id="im" href="hero.webp" media-type="image/webp"/></manifest><spine><itemref idref="p1"/></spine></package>"#,
            &[
                (
                    "OEBPS/front.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><img src="hero.webp"/></body></html>"#,
                ),
                ("OEBPS/hero.webp", webp_bytes),
            ],
        );
        let (bytes_spine, ext_spine) = epub::extract_epub_cover(&epub_spine).unwrap();
        assert_eq!(ext_spine, "webp");
        assert_eq!(bytes_spine, webp_bytes);

        // 6. Corrupt / non-raster bytes rejected cleanly, and no-cover EPUB returns None
        let epub_none = root.join("epub_none.epub");
        write_test_epub(
            &epub_none,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf"><metadata><meta name="cover" content="bad"/></metadata><manifest><item id="bad" href="bad.png" media-type="image/png"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            &[
                ("OEBPS/bad.png", b"NOT_AN_IMAGE_AT_ALL"),
                (
                    "OEBPS/c1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>A long body chapter without any cover artwork inside this paragraph so it is skipped.</p><p>More text here to exceed 120 characters comfortably across the chapter.</p></body></html>"#,
                ),
            ],
        );
        assert!(epub::extract_epub_cover(&epub_none).is_none());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn saves_and_validates_pdf_cover_bytes_and_replaces_stale_extension() {
        let root =
            std::env::temp_dir().join(format!("bookreader_pdf_cover_test_{}", uuid::Uuid::new_v4()));
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths.clone()).unwrap();

        let pdf_src = root.join("paper.pdf");
        fs::write(&pdf_src, b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n").unwrap();
        let mut pdf_meta = import_book(&pdf_src, &storage).unwrap();
        assert_eq!(pdf_meta.cover_filename, None);

        // Reject empty, invalid, and oversized payloads
        assert!(save_book_cover_bytes(&mut pdf_meta, &[], &paths).is_err());
        assert!(save_book_cover_bytes(&mut pdf_meta, b"<html>not-an-image</html>", &paths).is_err());
        let oversized = vec![0u8; MAX_UPLOADED_COVER_BYTES + 1];
        assert!(save_book_cover_bytes(&mut pdf_meta, &oversized, &paths).is_err());
        assert_eq!(pdf_meta.cover_filename, None);

        // Save PNG cover
        let png_bytes = b"\x89PNG\r\n\x1a\nPDFCOVERPNG";
        let png_dest = save_book_cover_bytes(&mut pdf_meta, png_bytes, &paths).unwrap();
        let expected_png_name = format!("{}.png", pdf_meta.id);
        assert_eq!(pdf_meta.cover_filename.as_deref(), Some(expected_png_name.as_str()));
        assert_eq!(fs::read(&png_dest).unwrap(), png_bytes);

        // Saving JPEG cover replaces old PNG file and updates extension cleanly
        let jpg_bytes = b"\xFF\xD8\xFF\xE0PDFCOVERJPG";
        let jpg_dest = save_book_cover_bytes(&mut pdf_meta, jpg_bytes, &paths).unwrap();
        let expected_jpg_name = format!("{}.jpg", pdf_meta.id);
        assert_eq!(pdf_meta.cover_filename.as_deref(), Some(expected_jpg_name.as_str()));
        assert_eq!(fs::read(&jpg_dest).unwrap(), jpg_bytes);
        assert!(!png_dest.exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn handle_media_request_serves_cached_covers_and_rejects_mismatches() {
        let root = std::env::temp_dir().join(format!(
            "bookreader_media_cover_test_{}",
            uuid::Uuid::new_v4()
        ));
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths.clone()).unwrap();

        let pdf_src = root.join("cover_test.pdf");
        fs::write(&pdf_src, b"%PDF-1.4\n%%EOF\n").unwrap();
        let mut book = import_book(&pdf_src, &storage).unwrap();

        // Missing cover -> 404
        let req_missing = Request::builder()
            .method("GET")
            .uri(format!("http://bookmedia.localhost/cover/{}/none.jpg", book.id))
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_media_request(&paths, &storage, &req_missing).status(),
            StatusCode::NOT_FOUND
        );

        let jpg_bytes = b"\xFF\xD8\xFF\xE0COVERDATA";
        save_book_cover_bytes(&mut book, jpg_bytes, &paths).unwrap();
        let cover_name = book.cover_filename.clone().unwrap();
        storage
            .set_book_cover_filename(&book.id, Some(cover_name.clone()))
            .unwrap();

        // Valid GET cover
        let req_ok = Request::builder()
            .method("GET")
            .uri(format!(
                "http://bookmedia.localhost/cover/{}/{}",
                book.id, cover_name
            ))
            .body(Vec::new())
            .unwrap();
        let res_ok = handle_media_request(&paths, &storage, &req_ok);
        assert_eq!(res_ok.status(), StatusCode::OK);
        assert_eq!(
            res_ok.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(res_ok.body(), jpg_bytes);

        // Valid HEAD cover
        let req_head = Request::builder()
            .method("HEAD")
            .uri(format!(
                "http://bookmedia.localhost/cover/{}/{}",
                book.id, cover_name
            ))
            .body(Vec::new())
            .unwrap();
        let res_head = handle_media_request(&paths, &storage, &req_head);
        assert_eq!(res_head.status(), StatusCode::OK);
        assert!(res_head.body().is_empty());

        // Wrong cover filename -> 404
        let req_wrong = Request::builder()
            .method("GET")
            .uri(format!(
                "http://bookmedia.localhost/cover/{}/other.png",
                book.id
            ))
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            handle_media_request(&paths, &storage, &req_wrong).status(),
            StatusCode::NOT_FOUND
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn backfills_older_epub_cover_into_storage_and_serves_over_media_protocol() {
        let root = std::env::temp_dir().join(format!(
            "bookreader_epub_backfill_test_{}",
            uuid::Uuid::new_v4()
        ));
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths.clone()).unwrap();

        let png_bytes = b"\x89PNG\r\n\x1a\nOLD_EPUB_COVER";
        let epub_path = root.join("legacy_epub.epub");
        write_test_epub(
            &epub_path,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/opf/3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Legacy EPUB</dc:title></metadata><manifest><item id="ci" href="cover.png" media-type="image/png" properties="cover-image"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            &[
                ("OEBPS/cover.png", png_bytes),
                (
                    "OEBPS/c1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Hello.</p></body></html>"#,
                ),
            ],
        );

        let mut imported = import_book(&epub_path, &storage).unwrap();
        let orig_cover = imported.cover_filename.clone().unwrap();
        let _ = fs::remove_file(paths.cover_path(&orig_cover).unwrap());
        imported = storage.set_book_cover_filename(&imported.id, None).unwrap();
        assert_eq!(imported.cover_filename, None);

        // Simulate background backfill on an older EPUB with cover_filename = None
        let mut to_backfill = storage.get_book(&imported.id).unwrap();
        let cached = extract_and_cache_book_cover(&mut to_backfill, &paths).unwrap();
        assert!(cached.is_file());
        let updated = storage
            .set_book_cover_filename(&to_backfill.id, to_backfill.cover_filename.clone())
            .unwrap();
        let cover_name = updated.cover_filename.clone().unwrap();

        let reloaded = Storage::load(paths.clone()).unwrap();
        assert_eq!(
            reloaded.get_book(&imported.id).unwrap().cover_filename.as_deref(),
            Some(cover_name.as_str())
        );

        let req = Request::builder()
            .method("GET")
            .uri(format!("http://bookmedia.localhost/cover/{}/{}", imported.id, cover_name))
            .body(Vec::new())
            .unwrap();
        let res = handle_media_request(&paths, &reloaded, &req);
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.body(), png_bytes);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn expands_dropped_files_and_folders_with_dedup_and_cap() {
        let root = std::env::temp_dir().join(format!(
            "bookreader_drop_expand_test_{}",
            uuid::Uuid::new_v4()
        ));
        let books_dir = root.join("books");
        let nested_dir = books_dir.join("nested");
        let macosx_dir = books_dir.join("__MACOSX");
        let hidden_dir = books_dir.join(".hidden");
        let empty_dir = root.join("empty_folder");
        fs::create_dir_all(&nested_dir).unwrap();
        fs::create_dir_all(&macosx_dir).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();
        fs::create_dir_all(&empty_dir).unwrap();

        let txt_a = books_dir.join("alpha.txt");
        let epub_b = nested_dir.join("beta.EPUB");
        let helper_png = books_dir.join("cover.png");
        let ds_store = books_dir.join(".DS_Store.txt");
        let mac_junk = macosx_dir.join("._alpha.txt");
        let hidden_book = hidden_dir.join("secret.txt");
        let top_zip = root.join("archive.zip");
        let top_pdf = root.join("manual.pdf");

        fs::write(&txt_a, "Hello world.").unwrap();
        fs::write(&epub_b, b"fake epub").unwrap();
        fs::write(&helper_png, b"png").unwrap();
        fs::write(&ds_store, "junk").unwrap();
        fs::write(&mac_junk, "junk").unwrap();
        fs::write(&hidden_book, "hidden").unwrap();
        fs::write(&top_zip, b"zip").unwrap();
        fs::write(&top_pdf, b"%PDF-1.4").unwrap();
        fs::write(empty_dir.join("notes.md"), "# notes").unwrap();

        // Drop overlapping file + folder, unsupported top-level zip, unsupported folder, missing path
        let raw = vec![
            txt_a.to_string_lossy().into_owned(),
            books_dir.to_string_lossy().into_owned(),
            top_zip.to_string_lossy().into_owned(),
            empty_dir.to_string_lossy().into_owned(),
            top_pdf.to_string_lossy().into_owned(),
            root.join("does_not_exist.epub").to_string_lossy().into_owned(),
        ];
        let expanded = expand_dropped_book_paths(&raw);
        assert_eq!(expanded.book_files.len(), 3);
        assert_eq!(
            expanded.book_files,
            vec![txt_a.clone(), epub_b.clone(), top_pdf.clone()]
        );
        // top_zip + empty_dir + missing file = 3 skipped (helper_png inside books_dir is ignored silently)
        assert_eq!(expanded.skipped_unsupported, 3);
        assert!(!expanded.truncated);

        // Verify truncation cap (and that duplicate paths do not falsely trigger truncation)
        let capped = expand_dropped_book_paths_with_limit(&raw, 2);
        assert_eq!(capped.book_files, vec![txt_a.clone(), epub_b.clone()]);
        assert!(capped.truncated);

        let exact_with_dup = vec![
            txt_a.to_string_lossy().into_owned(),
            epub_b.to_string_lossy().into_owned(),
            txt_a.to_string_lossy().into_owned(),
        ];
        let not_truncated = expand_dropped_book_paths_with_limit(&exact_with_dup, 2);
        assert_eq!(not_truncated.book_files, vec![txt_a.clone(), epub_b.clone()]);
        assert!(!not_truncated.truncated);

        // Integration check: import expanded txt + folder assignment into Storage
        let paths = AppPaths::from_roots(root.join("appdata"), root.join("data")).unwrap();
        let storage = Storage::load(paths).unwrap();
        let folder = storage.create_folder("Dropped Shelf").unwrap();
        let meta = import_book(&txt_a, &storage).unwrap();
        storage
            .move_books_to_folder(std::slice::from_ref(&meta.id), Some(&folder.id))
            .unwrap();
        let stored = storage.get_book(&meta.id).unwrap();
        assert_eq!(stored.folder_id.as_deref(), Some(folder.id.as_str()));
        assert_eq!(stored.title, "alpha");

        let _ = fs::remove_dir_all(root);
    }
}
