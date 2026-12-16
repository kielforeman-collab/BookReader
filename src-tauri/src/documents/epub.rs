//! `.epub` e-book parser extracting spine chapters, TOC, sentences, and embedded images.

use crate::documents::media_url;
use crate::documents::sentence_split::split_sentences;
use crate::documents::txt::escape_html;
use crate::models::{BookMeta, ChapterHtml, DocumentPayload, SentenceItem, TocEntry};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

const MAX_EPUB_COVER_BYTES: usize = 16 * 1024 * 1024;
const MAX_EPUB_COVER_XHTML_BYTES: usize = 2 * 1024 * 1024;
const MAX_EPUB_XML_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
struct ManifestEntry {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

/// Extracts the embedded cover raster image `(bytes, file_extension)` from an EPUB archive.
pub fn extract_epub_cover(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;

    let container_xml = read_zip_string_ci(&mut archive, "META-INF/container.xml")?;
    let container_doc = Document::parse(&container_xml).ok()?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))?
        .to_string();

    let opf_dir = parent_dir(&opf_path);
    let opf_xml = read_zip_string_ci(&mut archive, &opf_path)?;
    let opf_doc = Document::parse(&opf_xml).ok()?;

    let mut manifest_entries: Vec<ManifestEntry> = Vec::new();
    let mut by_id: HashMap<String, ManifestEntry> = HashMap::new();
    for item in opf_doc.descendants().filter(|n| n.tag_name().name() == "item") {
        if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
            let entry = ManifestEntry {
                id: id.to_string(),
                href: resolve_zip_path(&opf_dir, href),
                media_type: item.attribute("media-type").unwrap_or("").to_string(),
                properties: item.attribute("properties").unwrap_or("").to_string(),
            };
            by_id.insert(entry.id.clone(), entry.clone());
            manifest_entries.push(entry);
        }
    }

    let mut spine_files: Vec<String> = Vec::new();
    for itemref in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "itemref")
    {
        if let Some(idref) = itemref.attribute("idref")
            && let Some(entry) = by_id.get(idref)
        {
            spine_files.push(entry.href.clone());
        }
    }
    if spine_files.is_empty() {
        for entry in &manifest_entries {
            if is_xhtml_path(&entry.href) {
                spine_files.push(entry.href.clone());
            }
        }
    }

    // 1. EPUB 3: <item properties="cover-image" .../>
    for entry in &manifest_entries {
        if entry
            .properties
            .split_whitespace()
            .any(|p| p.eq_ignore_ascii_case("cover-image"))
            && let Some(found) = resolve_cover_candidate(&mut archive, &entry.href, &entry.media_type)
        {
            return Some(found);
        }
    }

    // 2. EPUB 2: <meta name="cover" content="..."/>
    for meta in opf_doc.descendants().filter(|n| n.tag_name().name() == "meta") {
        let is_cover_meta = meta
            .attribute("name")
            .is_some_and(|n| n.trim().eq_ignore_ascii_case("cover"));
        if !is_cover_meta {
            continue;
        }
        let Some(content) = meta.attribute("content").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(entry) = by_id.get(content)
            && let Some(found) = resolve_cover_candidate(&mut archive, &entry.href, &entry.media_type)
        {
            return Some(found);
        }
        let resolved = resolve_zip_path(&opf_dir, content);
        if let Some(found) = resolve_cover_candidate(&mut archive, &resolved, "") {
            return Some(found);
        }
        let content_lower = content.to_ascii_lowercase();
        for entry in &manifest_entries {
            let href_lower = entry.href.to_ascii_lowercase();
            let file_name = href_lower.rsplit('/').next().unwrap_or(&href_lower);
            if (href_lower == content_lower || file_name == content_lower)
                && let Some(found) = resolve_cover_candidate(&mut archive, &entry.href, &entry.media_type)
            {
                return Some(found);
            }
        }
    }

    // 3. EPUB 2 guide: <guide><reference type="cover" href="..."/>
    for reference in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "reference")
    {
        let is_cover_ref = reference
            .attribute("type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("cover"));
        if !is_cover_ref {
            continue;
        }
        if let Some(href) = reference.attribute("href") {
            let resolved = resolve_zip_path(&opf_dir, href);
            if let Some(found) = resolve_cover_candidate(&mut archive, &resolved, "") {
                return Some(found);
            }
        }
    }

    // 4. Manifest heuristic: raster image whose id or filename stem mentions "cover"
    for entry in &manifest_entries {
        if !is_manifest_raster_image(entry) {
            continue;
        }
        let id_has_cover = entry.id.to_ascii_lowercase().contains("cover");
        let file_name = entry
            .href
            .rsplit('/')
            .next()
            .unwrap_or(&entry.href)
            .to_ascii_lowercase();
        let stem = file_name.split('.').next().unwrap_or(&file_name);
        if (id_has_cover || stem.contains("cover"))
            && let Some(found) = load_raster_cover(&mut archive, &entry.href)
        {
            return Some(found);
        }
    }

    // 5. First spine page fallback: cover/titlepage document or minimal-text image page
    if let Some(first_spine) = spine_files.first()
        && is_likely_cover_spine_page(&mut archive, first_spine)
        && let Some(found) = extract_first_raster_image_from_xhtml(&mut archive, first_spine)
    {
        return Some(found);
    }

    None
}

fn is_xhtml_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".xhtml") || lower.ends_with(".html") || lower.ends_with(".htm")
}

fn is_manifest_raster_image(entry: &ManifestEntry) -> bool {
    let mt = entry.media_type.to_ascii_lowercase();
    if mt.starts_with("image/") {
        return mt != "image/svg+xml";
    }
    let lower = entry.href.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
}

fn resolve_cover_candidate(
    archive: &mut ZipArchive<File>,
    zip_path: &str,
    media_type: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let mt_lower = media_type.to_ascii_lowercase();
    let is_html = mt_lower.contains("html") || is_xhtml_path(zip_path);
    if is_html {
        return extract_first_raster_image_from_xhtml(archive, zip_path);
    }
    if let Some(found) = load_raster_cover(archive, zip_path) {
        return Some(found);
    }
    None
}

fn load_raster_cover(
    archive: &mut ZipArchive<File>,
    zip_path: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let bytes = read_zip_bytes_ci(archive, zip_path, MAX_EPUB_COVER_BYTES)?;
    let ext = detect_raster_ext(&bytes)?;
    Some((bytes, ext))
}

fn is_likely_cover_spine_page(archive: &mut ZipArchive<File>, xhtml_zip_path: &str) -> bool {
    let fname = xhtml_zip_path
        .rsplit('/')
        .next()
        .unwrap_or(xhtml_zip_path)
        .to_ascii_lowercase();
    if fname.contains("cover") || fname.contains("titlepage") {
        return true;
    }
    let Some(raw) = read_zip_string_ci(archive, xhtml_zip_path) else {
        return false;
    };
    let sanitized = sanitize_epub_xhtml_for_xml(&raw);
    let Ok(doc) = Document::parse(&sanitized) else {
        return false;
    };
    let Some(body) = doc.descendants().find(|n| n.tag_name().name() == "body") else {
        return false;
    };
    collect_text(body).chars().count() <= 120
}

fn extract_first_raster_image_from_xhtml(
    archive: &mut ZipArchive<File>,
    xhtml_zip_path: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let raw_bytes = read_zip_bytes_ci(archive, xhtml_zip_path, MAX_EPUB_COVER_XHTML_BYTES)?;
    let raw = String::from_utf8_lossy(&raw_bytes);
    let sanitized = sanitize_epub_xhtml_for_xml(&raw);
    let doc = Document::parse(&sanitized).ok()?;
    let page_dir = parent_dir(xhtml_zip_path);

    for desc in doc.descendants().filter(|n| n.is_element()) {
        let tag = desc.tag_name().name().to_ascii_lowercase();
        let raw_ref = if tag == "img" {
            desc.attribute("src")
        } else if tag == "image" {
            desc.attributes()
                .find(|a| a.name() == "href")
                .map(|a| a.value())
        } else {
            None
        };
        let Some(href) = raw_ref.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let lower_href = href.to_ascii_lowercase();
        if lower_href.starts_with("data:")
            || lower_href.starts_with("http://")
            || lower_href.starts_with("https://")
        {
            continue;
        }
        let resolved = resolve_zip_path(&page_dir, href);
        if let Some(found) = load_raster_cover(archive, &resolved) {
            return Some(found);
        }
    }
    None
}

fn read_zip_string_ci(archive: &mut ZipArchive<File>, zip_path: &str) -> Option<String> {
    let bytes = read_zip_bytes_ci(archive, zip_path, MAX_EPUB_COVER_XHTML_BYTES)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_zip_entry_bounded<R: Read>(
    entry: R,
    zip_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    entry
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed reading {zip_path}: {e}"))?;
    if buf.len() > max_bytes {
        return Err(format!("Archive entry {zip_path} exceeds maximum allowed size"));
    }
    Ok(buf)
}

fn read_zip_bytes_ci_result(
    archive: &mut ZipArchive<File>,
    zip_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Ok(entry) = archive.by_name(zip_path) {
        return read_zip_entry_bounded(entry, zip_path, max_bytes);
    }

    let matched_name = archive
        .file_names()
        .flatten()
        .find(|name| name.eq_ignore_ascii_case(zip_path))
        .map(|s| s.into_owned())
        .ok_or_else(|| format!("Missing archive entry {zip_path}"))?;

    let entry = archive
        .by_name(&matched_name)
        .map_err(|e| format!("Missing archive entry {zip_path}: {e}"))?;
    read_zip_entry_bounded(entry, &matched_name, max_bytes)
}

fn read_zip_bytes_ci(
    archive: &mut ZipArchive<File>,
    zip_path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    read_zip_bytes_ci_result(archive, zip_path, max_bytes)
        .ok()
        .filter(|buf| !buf.is_empty())
}

fn read_epub_zip_string(archive: &mut ZipArchive<File>, zip_path: &str) -> Result<String, String> {
    let bytes = read_zip_bytes_ci_result(archive, zip_path, MAX_EPUB_XML_BYTES)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn detect_raster_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        Some("bmp")
    } else {
        None
    }
}

pub fn parse_epub(path: &Path, mut book: BookMeta) -> Result<DocumentPayload, String> {
    let file = File::open(path).map_err(|e| format!("Failed opening EPUB: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid EPUB zip archive: {e}"))?;

    let container_xml = read_epub_zip_string(&mut archive, "META-INF/container.xml")?;
    let container_doc =
        Document::parse(&container_xml).map_err(|e| format!("Invalid container.xml: {e}"))?;
    let raw_opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "EPUB missing rootfile full-path".to_string())?;
    let opf_path = resolve_zip_path("", raw_opf_path);

    let opf_dir = parent_dir(&opf_path);
    let opf_xml = read_epub_zip_string(&mut archive, &opf_path)?;
    let opf_doc = Document::parse(&opf_xml).map_err(|e| format!("Invalid OPF XML: {e}"))?;

    if book.title.is_empty()
        && let Some(meta_title) = opf_doc
            .descendants()
            .find(|n| n.tag_name().name() == "title")
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|t| !t.is_empty())
    {
        book.title = meta_title.to_string();
    }

    let mut manifest: HashMap<String, String> = HashMap::new();
    let mut manifest_order: Vec<String> = Vec::new();
    let mut ncx_path: Option<String> = None;
    let mut nav_path: Option<String> = None;
    for item in opf_doc.descendants().filter(|n| n.tag_name().name() == "item") {
        if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
            let resolved = resolve_zip_path(&opf_dir, href);
            if item
                .attribute("media-type")
                .is_some_and(|mt| mt.trim().eq_ignore_ascii_case("application/x-dtbncx+xml"))
            {
                ncx_path = Some(resolved.clone());
            }
            if nav_path.is_none()
                && item
                    .attribute("properties")
                    .is_some_and(|props| props.split_whitespace().any(|p| p.eq_ignore_ascii_case("nav")))
            {
                nav_path = Some(resolved.clone());
            }
            manifest.insert(id.to_string(), resolved.clone());
            manifest_order.push(resolved);
        }
    }

    let mut spine_files: Vec<String> = Vec::new();
    for itemref in opf_doc
        .descendants()
        .filter(|n| n.tag_name().name() == "itemref")
    {
        if let Some(idref) = itemref.attribute("idref")
            && let Some(path) = manifest.get(idref)
        {
            spine_files.push(path.clone());
        }
    }

    // Fallback if spine was empty: use HTML/XHTML manifest entries in manifest declaration order
    if spine_files.is_empty() {
        for p in manifest_order {
            if is_xhtml_path(&p) {
                spine_files.push(p);
            }
        }
    }

    let ncx_titles = ncx_path
        .as_deref()
        .map(|p| read_ncx_titles(&mut archive, p))
        .unwrap_or_default();
    let toc_titles = if ncx_titles.is_empty() {
        nav_path
            .as_deref()
            .map(|p| read_nav_titles(&mut archive, p))
            .unwrap_or_default()
    } else {
        ncx_titles
    };

    let mut sentences: Vec<SentenceItem> = Vec::new();
    let mut toc: Vec<TocEntry> = Vec::new();
    let mut html_chapters: Vec<ChapterHtml> = Vec::new();
    let mut paragraph_idx = 0usize;

    for chapter_zip_path in &spine_files {
        let Ok(raw_xhtml) = read_epub_zip_string(&mut archive, chapter_zip_path) else {
            continue;
        };
        let xhtml = sanitize_epub_xhtml_for_xml(&raw_xhtml);
        let Ok(doc) = Document::parse(&xhtml) else {
            tracing::warn!(chapter = %chapter_zip_path, "Skipping unparseable EPUB chapter");
            continue;
        };

        let chap_idx = html_chapters.len();
        let chapter_dir = parent_dir(chapter_zip_path);
        let start_sid = sentences.len();
        let mut chap_html = String::with_capacity(xhtml.len());
        let mut inferred_title: Option<String> =
            toc_titles.get(&chapter_zip_path.to_ascii_lowercase()).cloned();

        if let Some(body) = doc.descendants().find(|n| n.tag_name().name() == "body") {
            for child in body.children() {
                walk_epub_node(
                    child,
                    &book.id,
                    &chapter_dir,
                    chap_idx,
                    &mut inferred_title,
                    &mut sentences,
                    &mut chap_html,
                    &mut paragraph_idx,
                );
            }
        }

        if chap_html.trim().is_empty() {
            continue;
        }

        let title = inferred_title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("Section {}", html_chapters.len() + 1));

        toc.push(TocEntry {
            title: title.clone(),
            sentence_idx: start_sid,
            page: None,
            level: 1,
        });
        html_chapters.push(ChapterHtml {
            title,
            html: chap_html,
        });
    }

    book.total_sentences = sentences.len();
    book.total_words = sentences
        .iter()
        .map(|s| s.text.split_whitespace().count())
        .sum();

    Ok(DocumentPayload {
        book,
        sentences,
        toc,
        html_chapters,
    })
}

fn is_epub_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "section"
            | "article"
            | "aside"
            | "main"
            | "header"
            | "footer"
            | "nav"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "figure"
            | "figcaption"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "hr"
            | "img"
            | "svg"
    )
}

fn emit_epub_text_block(
    tag: &str,
    raw_text: &str,
    is_heading: bool,
    chapter_idx: usize,
    inferred_title: &mut Option<String>,
    sentences: &mut Vec<SentenceItem>,
    out_html: &mut String,
    paragraph_idx: &mut usize,
) {
    let cleaned = raw_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return;
    }

    if is_heading && inferred_title.is_none() {
        *inferred_title = Some(cleaned.to_string());
    }

    let parts = split_sentences(cleaned);
    if parts.is_empty() {
        return;
    }

    out_html.push('<');
    out_html.push_str(tag);
    out_html.push('>');
    let last_i = parts.len() - 1;
    for (idx, sent) in parts.into_iter().enumerate() {
        let sid = sentences.len();
        let is_para_end = idx == last_i;
        sentences.push(SentenceItem {
            id: sid,
            text: sent.clone(),
            page: None,
            paragraph_idx: *paragraph_idx,
            is_paragraph_end: is_para_end,
            is_section_break: is_heading && is_para_end,
            chapter_idx: Some(chapter_idx),
        });
        if idx > 0 {
            out_html.push(' ');
        }
        out_html.push_str(&format!(
            r#"<span class="br-sent" data-sid="{sid}">{}</span>"#,
            escape_html(&sent)
        ));
    }
    out_html.push_str("</");
    out_html.push_str(tag);
    out_html.push_str(">\n");
    *paragraph_idx += 1;
}

#[allow(clippy::too_many_arguments)]
fn walk_epub_node(
    node: Node,
    book_id: &str,
    chapter_dir: &str,
    chapter_idx: usize,
    inferred_title: &mut Option<String>,
    sentences: &mut Vec<SentenceItem>,
    out_html: &mut String,
    paragraph_idx: &mut usize,
) {
    if node.is_text() {
        if let Some(t) = node.text() {
            emit_epub_text_block(
                "p",
                t,
                false,
                chapter_idx,
                inferred_title,
                sentences,
                out_html,
                paragraph_idx,
            );
        }
        return;
    }
    if !node.is_element() {
        return;
    }

    let tag = node.tag_name().name().to_ascii_lowercase();
    match tag.as_str() {
        "script" | "style" | "iframe" | "object" | "embed" => return,
        "img" => {
            if let Some(src) = node.attribute("src") {
                let resolved = resolve_zip_path(chapter_dir, src);
                let url = media_url("epub", book_id, &resolved);
                let alt = node.attribute("alt").unwrap_or("Book image");
                out_html.push_str(&format!(
                    r#"<figure class="br-figure"><img src="{}" alt="{}" loading="lazy" decoding="async"/></figure>"#,
                    escape_html(&url),
                    escape_html(alt)
                ));
            }
            return;
        }
        "svg" => {
            // Preserve embedded SVG cover/illustration images
            for desc in node.descendants() {
                if desc.tag_name().name() == "image"
                    && let Some(href) = desc
                        .attributes()
                        .find(|a| a.name() == "href")
                        .map(|a| a.value())
                {
                    let resolved = resolve_zip_path(chapter_dir, href);
                    let url = media_url("epub", book_id, &resolved);
                    out_html.push_str(&format!(
                        r#"<figure class="br-figure"><img src="{}" alt="Illustration" loading="lazy" decoding="async"/></figure>"#,
                        escape_html(&url)
                    ));
                }
            }
            return;
        }
        "table" => {
            out_html.push_str("<div class=\"br-table-wrap\"><table>");
            for child in node.children() {
                walk_epub_node(
                    child,
                    book_id,
                    chapter_dir,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
            }
            out_html.push_str("</table></div>\n");
            return;
        }
        "thead" | "tbody" | "tfoot" => {
            for child in node.children() {
                walk_epub_node(
                    child,
                    book_id,
                    chapter_dir,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
            }
            return;
        }
        "tr" => {
            out_html.push_str("<tr>");
            for child in node.children() {
                walk_epub_node(
                    child,
                    book_id,
                    chapter_dir,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
            }
            out_html.push_str("</tr>");
            return;
        }
        "td" | "th" => {
            out_html.push_str("<td>");
            walk_epub_children_mixed(
                node,
                book_id,
                chapter_dir,
                chapter_idx,
                inferred_title,
                sentences,
                out_html,
                paragraph_idx,
            );
            out_html.push_str("</td>");
            return;
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "blockquote" | "li" => {
            let has_nested_block = (tag == "blockquote" || tag == "li")
                && node
                    .children()
                    .any(|c| c.is_element() && is_epub_block_tag(&c.tag_name().name().to_ascii_lowercase()));
            if has_nested_block {
                out_html.push('<');
                out_html.push_str(&tag);
                out_html.push('>');
                walk_epub_children_mixed(
                    node,
                    book_id,
                    chapter_dir,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
                out_html.push_str("</");
                out_html.push_str(&tag);
                out_html.push_str(">\n");
                return;
            }

            // Render any nested images in this leaf block first
            for desc in node.descendants() {
                if desc.is_element()
                    && desc.tag_name().name().eq_ignore_ascii_case("img")
                    && let Some(src) = desc.attribute("src")
                {
                    let resolved = resolve_zip_path(chapter_dir, src);
                    let url = media_url("epub", book_id, &resolved);
                    out_html.push_str(&format!(
                        r#"<figure class="br-figure"><img src="{}" alt="Book image" loading="lazy" decoding="async"/></figure>"#,
                        escape_html(&url)
                    ));
                }
            }

            let raw_text = collect_text(node);
            emit_epub_text_block(
                &tag,
                &raw_text,
                tag.starts_with('h'),
                chapter_idx,
                inferred_title,
                sentences,
                out_html,
                paragraph_idx,
            );
            return;
        }
        "hr" => {
            out_html.push_str("<hr/>\n");
            return;
        }
        _ => {}
    }

    let has_block_child = node
        .children()
        .any(|c| c.is_element() && is_epub_block_tag(&c.tag_name().name().to_ascii_lowercase()));

    if has_block_child {
        walk_epub_children_mixed(
            node,
            book_id,
            chapter_dir,
            chapter_idx,
            inferred_title,
            sentences,
            out_html,
            paragraph_idx,
        );
    } else {
        for desc in node.descendants() {
            if desc.is_element()
                && desc.tag_name().name().eq_ignore_ascii_case("img")
                && let Some(src) = desc.attribute("src")
            {
                let resolved = resolve_zip_path(chapter_dir, src);
                let url = media_url("epub", book_id, &resolved);
                out_html.push_str(&format!(
                    r#"<figure class="br-figure"><img src="{}" alt="Book image" loading="lazy" decoding="async"/></figure>"#,
                    escape_html(&url)
                ));
            }
        }
        let raw_text = collect_text(node);
        emit_epub_text_block(
            "p",
            &raw_text,
            false,
            chapter_idx,
            inferred_title,
            sentences,
            out_html,
            paragraph_idx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_epub_children_mixed(
    parent: Node,
    book_id: &str,
    chapter_dir: &str,
    chapter_idx: usize,
    inferred_title: &mut Option<String>,
    sentences: &mut Vec<SentenceItem>,
    out_html: &mut String,
    paragraph_idx: &mut usize,
) {
    let mut inline_buf = String::new();
    for child in parent.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                inline_buf.push_str(t);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        let ctag = child.tag_name().name().to_ascii_lowercase();
        if matches!(ctag.as_str(), "script" | "style" | "iframe" | "object" | "embed") {
            continue;
        }
        if is_epub_block_tag(&ctag) {
            if !inline_buf.trim().is_empty() {
                emit_epub_text_block(
                    "p",
                    &inline_buf,
                    false,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
            }
            inline_buf.clear();
            walk_epub_node(
                child,
                book_id,
                chapter_dir,
                chapter_idx,
                inferred_title,
                sentences,
                out_html,
                paragraph_idx,
            );
        } else if child
            .descendants()
            .any(|d| d.is_element() && is_epub_block_tag(&d.tag_name().name().to_ascii_lowercase()))
        {
            if !inline_buf.trim().is_empty() {
                emit_epub_text_block(
                    "p",
                    &inline_buf,
                    false,
                    chapter_idx,
                    inferred_title,
                    sentences,
                    out_html,
                    paragraph_idx,
                );
            }
            inline_buf.clear();
            walk_epub_children_mixed(
                child,
                book_id,
                chapter_dir,
                chapter_idx,
                inferred_title,
                sentences,
                out_html,
                paragraph_idx,
            );
        } else {
            collect_text_into(child, &mut inline_buf);
        }
    }
    if !inline_buf.trim().is_empty() {
        emit_epub_text_block(
            "p",
            &inline_buf,
            false,
            chapter_idx,
            inferred_title,
            sentences,
            out_html,
            paragraph_idx,
        );
    }
}

fn collect_text(node: Node) -> String {
    let mut buf = String::new();
    collect_text_into(node, &mut buf);
    buf.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collect_text_into(node: Node, buf: &mut String) {
    if node.is_text() {
        if let Some(t) = node.text() {
            buf.push_str(t);
        }
        return;
    }
    if !node.is_element() {
        return;
    }
    let tag = node.tag_name().name().to_ascii_lowercase();
    if matches!(tag.as_str(), "script" | "style" | "iframe" | "object" | "embed" | "svg") {
        return;
    }
    if tag == "br" {
        buf.push(' ');
        return;
    }
    let is_block = is_epub_block_tag(&tag);
    if is_block && !buf.is_empty() && !buf.ends_with(char::is_whitespace) {
        buf.push(' ');
    }
    for child in node.children() {
        collect_text_into(child, buf);
    }
    if is_block && !buf.is_empty() && !buf.ends_with(char::is_whitespace) {
        buf.push(' ');
    }
}

fn read_ncx_titles(archive: &mut ZipArchive<File>, ncx_path: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(raw_xml) = read_epub_zip_string(archive, ncx_path) else {
        return map;
    };
    let xml = sanitize_epub_xhtml_for_xml(&raw_xml);
    let Ok(doc) = Document::parse(&xml) else {
        return map;
    };
    let ncx_dir = parent_dir(ncx_path);
    for np in doc.descendants().filter(|n| n.tag_name().name() == "navPoint") {
        let label = np
            .children()
            .find(|n| n.tag_name().name() == "navLabel")
            .and_then(|l| l.descendants().find(|n| n.tag_name().name() == "text"))
            .map(collect_text)
            .filter(|t| !t.is_empty());
        let src = np
            .children()
            .find(|n| n.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"));
        if let (Some(label), Some(src)) = (label, src) {
            let clean_src = src.split('#').next().unwrap_or(src).trim();
            if clean_src.is_empty() {
                continue;
            }
            let resolved = resolve_zip_path(&ncx_dir, clean_src);
            if !resolved.is_empty() {
                map.entry(resolved.to_ascii_lowercase())
                    .or_insert(label);
            }
        }
    }
    map
}

fn inject_epub_namespace(xml: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let idx = lower.find("<html").or_else(|| lower.find("<nav"))?;
    let tag_len = if lower[idx..].starts_with("<html") { 5 } else { 4 };
    let after = idx + tag_len;
    let next = xml.as_bytes().get(after).copied()?;
    if !next.is_ascii_whitespace() && next != b'>' {
        return None;
    }
    let mut patched = String::with_capacity(xml.len() + 48);
    patched.push_str(&xml[..after]);
    patched.push_str(r#" xmlns:epub="http://www.idpf.org/2007/ops""#);
    patched.push_str(&xml[after..]);
    Some(patched)
}

fn read_nav_titles(archive: &mut ZipArchive<File>, nav_path: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(raw_xml) = read_epub_zip_string(archive, nav_path) else {
        return map;
    };
    let mut xml = sanitize_epub_xhtml_for_xml(&raw_xml);
    let doc = match Document::parse(&xml) {
        Ok(d) => d,
        Err(_) if xml.contains("epub:") && !xml.contains("xmlns:epub") => {
            let Some(patched) = inject_epub_namespace(&xml) else {
                return map;
            };
            xml = patched;
            let Ok(d) = Document::parse(&xml) else {
                return map;
            };
            d
        }
        Err(_) => return map,
    };

    let nav_dir = parent_dir(nav_path);
    let all_navs: Vec<Node> = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("nav"))
        .collect();

    let is_toc_nav = |n: &Node| -> bool {
        n.attributes().any(|a| {
            let name = a.name();
            (name.eq_ignore_ascii_case("type")
                && a.value()
                    .split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("toc")))
                || (name.eq_ignore_ascii_case("role")
                    && a.value()
                        .split_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("doc-toc")))
        })
    };

    let is_excluded_nav = |n: &Node| -> bool {
        n.attributes().any(|a| {
            a.name().eq_ignore_ascii_case("type")
                && a.value().split_whitespace().any(|t| {
                    t.eq_ignore_ascii_case("landmarks")
                        || t.eq_ignore_ascii_case("page-list")
                        || t.eq_ignore_ascii_case("loi")
                        || t.eq_ignore_ascii_case("lot")
                })
        })
    };

    let target_navs: Vec<Node> = {
        let explicit: Vec<Node> = all_navs.iter().copied().filter(is_toc_nav).collect();
        if !explicit.is_empty() {
            explicit
        } else {
            let by_id: Vec<Node> = all_navs
                .iter()
                .copied()
                .filter(|n| {
                    n.attribute("id")
                        .is_some_and(|id| id.to_ascii_lowercase().contains("toc"))
                })
                .collect();
            if !by_id.is_empty() {
                by_id
            } else {
                all_navs
                    .into_iter()
                    .filter(|n| !is_excluded_nav(n))
                    .take(1)
                    .collect()
            }
        }
    };

    for nav in target_navs {
        for a in nav
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("a"))
        {
            let Some(href) = a.attribute("href") else {
                continue;
            };
            let clean_src = href.split('#').next().unwrap_or(href).trim();
            if clean_src.is_empty() {
                continue;
            }
            let label = collect_text(a);
            if label.is_empty() {
                continue;
            }
            let resolved = resolve_zip_path(&nav_dir, clean_src);
            if !resolved.is_empty() {
                map.entry(resolved.to_ascii_lowercase())
                    .or_insert(label);
            }
        }
    }
    map
}

fn parent_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

/// Resolves relative archive paths cleanly without directory traversal outside the archive.
pub fn resolve_zip_path(base_dir: &str, href: &str) -> String {
    let without_frag = href.split('#').next().unwrap_or(href);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let decoded = percent_decode(without_query);
    let mut parts: Vec<&str> = if decoded.starts_with('/') || base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|p| !p.is_empty()).collect()
    };
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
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

/// Strips DOCTYPE declarations and resolves HTML named entities so strict XML parsing
/// (`roxmltree`) succeeds on real-world EPUB 2/3 chapters without silently dropping content.
pub fn sanitize_epub_xhtml_for_xml(raw: &str) -> String {
    let without_doctype = strip_doctype_declarations(raw);
    let mut out = String::with_capacity(without_doctype.len());
    let bytes = without_doctype.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = without_doctype[i + 1..].find(';')
                && semi_rel > 0
                && semi_rel <= 16
            {
                let entity = &without_doctype[i + 1..i + 1 + semi_rel];
                let is_xml_builtin = matches!(entity, "amp" | "lt" | "gt" | "quot" | "apos");
                let is_numeric = is_valid_numeric_entity(entity);

                if is_xml_builtin || is_numeric {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                    i += 1 + semi_rel + 1;
                    continue;
                }
                if entity.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    if let Some(decoded) = decode_html_entity(entity) {
                        out.push_str(decoded);
                    } else {
                        out.push_str("&amp;");
                        out.push_str(entity);
                        out.push(';');
                    }
                    i += 1 + semi_rel + 1;
                    continue;
                }
            }
            // Bare stray `&` not forming a valid XML entity reference
            out.push_str("&amp;");
            i += 1;
            continue;
        }

        let ch = without_doctype[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_doctype_declarations(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes.len() - i >= 9 && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype") {
            let mut j = i + 9;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else {
                    match b {
                        b'"' | b'\'' => quote = Some(b),
                        b'[' => bracket_depth += 1,
                        b']' if bracket_depth > 0 => bracket_depth -= 1,
                        b'>' if bracket_depth == 0 => {
                            j += 1;
                            break;
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_valid_numeric_entity(entity: &str) -> bool {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else if let Some(dec) = entity.strip_prefix('#') {
        !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit())
    } else {
        false
    }
}

fn decode_html_entity(name: &str) -> Option<&'static str> {
    match name {
        "nbsp" | "thinsp" | "ensp" | "emsp" => Some(" "),
        "shy" => Some(""),
        "mdash" => Some("—"),
        "ndash" => Some("–"),
        "hellip" => Some("…"),
        "lsquo" => Some("‘"),
        "rsquo" => Some("’"),
        "sbquo" => Some("‚"),
        "ldquo" => Some("“"),
        "rdquo" => Some("”"),
        "bdquo" => Some("„"),
        "laquo" => Some("«"),
        "raquo" => Some("»"),
        "bull" => Some("•"),
        "middot" => Some("·"),
        "sect" => Some("§"),
        "copy" => Some("©"),
        "reg" => Some("®"),
        "trade" => Some("™"),
        "deg" => Some("°"),
        "times" => Some("×"),
        "divide" => Some("÷"),
        "plusmn" => Some("±"),
        "iexcl" => Some("¡"),
        "iquest" => Some("¿"),
        "cent" => Some("¢"),
        "pound" => Some("£"),
        "euro" => Some("€"),
        "yen" => Some("¥"),
        "aacute" => Some("á"),
        "Aacute" => Some("Á"),
        "agrave" => Some("à"),
        "Agrave" => Some("À"),
        "acirc" => Some("â"),
        "Acirc" => Some("Â"),
        "atilde" => Some("ã"),
        "Atilde" => Some("Ã"),
        "auml" => Some("ä"),
        "Auml" => Some("Ä"),
        "aelig" => Some("æ"),
        "AElig" => Some("Æ"),
        "ccedil" => Some("ç"),
        "Ccedil" => Some("Ç"),
        "eacute" => Some("é"),
        "Eacute" => Some("É"),
        "egrave" => Some("è"),
        "Egrave" => Some("È"),
        "ecirc" => Some("ê"),
        "Ecirc" => Some("Ê"),
        "euml" => Some("ë"),
        "Euml" => Some("Ë"),
        "iacute" => Some("í"),
        "Iacute" => Some("Í"),
        "igrave" => Some("ì"),
        "Igrave" => Some("Ì"),
        "icirc" => Some("î"),
        "Icirc" => Some("Î"),
        "iuml" => Some("ï"),
        "Iuml" => Some("Ï"),
        "ntilde" => Some("ñ"),
        "Ntilde" => Some("Ñ"),
        "oacute" => Some("ó"),
        "Oacute" => Some("Ó"),
        "ograve" => Some("ò"),
        "Ograve" => Some("Ò"),
        "ocirc" => Some("ô"),
        "Ocirc" => Some("Ô"),
        "otilde" => Some("õ"),
        "Otilde" => Some("Õ"),
        "ouml" => Some("ö"),
        "Ouml" => Some("Ö"),
        "oelig" => Some("œ"),
        "OElig" => Some("Œ"),
        "szlig" => Some("ß"),
        "uacute" => Some("ú"),
        "Uacute" => Some("Ú"),
        "ugrave" => Some("ù"),
        "Ugrave" => Some("Ù"),
        "ucirc" => Some("û"),
        "Ucirc" => Some("Û"),
        "uuml" => Some("ü"),
        "Uuml" => Some("Ü"),
        "yacute" => Some("ý"),
        "Yacute" => Some("Ý"),
        "yuml" => Some("ÿ"),
        "Yuml" => Some("Ÿ"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BookFormat;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn write_test_epub(name: &str, spine_ids: &[&str], manifest_items: &[(&str, &str)], files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("bookreader_epub_{}_{}.epub", name, uuid::Uuid::new_v4()));
        let f = File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();

        zw.start_file("META-INF/container.xml", opts).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ).unwrap();

        let mut opf = String::from(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Test EPUB</dc:title></metadata><manifest>"#,
        );
        for (id, href) in manifest_items {
            opf.push_str(&format!(
                r#"<item id="{id}" href="{href}" media-type="application/xhtml+xml"/>"#
            ));
        }
        opf.push_str("</manifest><spine>");
        for idref in spine_ids {
            opf.push_str(&format!(r#"<itemref idref="{idref}"/>"#));
        }
        opf.push_str("</spine></package>");

        zw.start_file("OEBPS/content.opf", opts).unwrap();
        zw.write_all(opf.as_bytes()).unwrap();

        for (rel_path, content) in files {
            zw.start_file(*rel_path, opts).unwrap();
            zw.write_all(content).unwrap();
        }
        zw.finish().unwrap();
        path
    }

    fn test_book_meta(id: &str) -> BookMeta {
        BookMeta {
            id: id.to_string(),
            format: BookFormat::Epub,
            ..Default::default()
        }
    }

    #[test]
    fn parse_epub_empty_cover_keeps_chapter_idx_aligned() {
        let epub_path = write_test_epub(
            "empty_cover",
            &["cover", "c1", "c2"],
            &[
                ("cover", "cover.xhtml"),
                ("c1", "ch1.xhtml"),
                ("c2", "ch2.xhtml"),
            ],
            &[
                (
                    "OEBPS/cover.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body>   </body></html>"#,
                ),
                (
                    "OEBPS/ch1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>First chapter.</p></body></html>"#,
                ),
                (
                    "OEBPS/ch2.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Second chapter.</p></body></html>"#,
                ),
            ],
        );

        let payload = parse_epub(&epub_path, test_book_meta("epub-empty-cover")).unwrap();
        let _ = std::fs::remove_file(&epub_path);

        assert_eq!(payload.html_chapters.len(), 2);
        assert_eq!(payload.toc.len(), 2);
        assert_eq!(payload.sentences.len(), 2);
        assert_eq!(payload.sentences[0].text, "First chapter.");
        assert_eq!(payload.sentences[0].chapter_idx, Some(0));
        assert_eq!(payload.sentences[1].text, "Second chapter.");
        assert_eq!(payload.sentences[1].chapter_idx, Some(1));
        assert_eq!(payload.toc[0].sentence_idx, 0);
        assert_eq!(payload.toc[1].sentence_idx, 1);
    }

    #[test]
    fn parse_epub_missing_or_unparseable_mid_spine_keeps_chapter_idx_aligned() {
        let missing_path = write_test_epub(
            "missing_mid",
            &["c1", "missing", "c2"],
            &[
                ("c1", "ch1.xhtml"),
                ("missing", "missing.xhtml"),
                ("c2", "ch2.xhtml"),
            ],
            &[
                (
                    "OEBPS/ch1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>First chapter.</p></body></html>"#,
                ),
                (
                    "OEBPS/ch2.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Second chapter.</p></body></html>"#,
                ),
            ],
        );
        let missing_payload = parse_epub(&missing_path, test_book_meta("epub-missing-mid")).unwrap();
        let _ = std::fs::remove_file(&missing_path);

        assert_eq!(missing_payload.html_chapters.len(), 2);
        assert_eq!(missing_payload.toc.len(), 2);
        assert_eq!(missing_payload.sentences.len(), 2);
        assert_eq!(missing_payload.sentences[0].chapter_idx, Some(0));
        assert_eq!(missing_payload.sentences[1].chapter_idx, Some(1));
        assert_eq!(missing_payload.toc[0].sentence_idx, 0);
        assert_eq!(missing_payload.toc[1].sentence_idx, 1);

        let broken_path = write_test_epub(
            "broken_mid",
            &["c1", "broken", "c2"],
            &[
                ("c1", "ch1.xhtml"),
                ("broken", "broken.xhtml"),
                ("c2", "ch2.xhtml"),
            ],
            &[
                (
                    "OEBPS/ch1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>First chapter.</p></body></html>"#,
                ),
                (
                    "OEBPS/broken.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Unclosed"#,
                ),
                (
                    "OEBPS/ch2.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Second chapter.</p></body></html>"#,
                ),
            ],
        );
        let broken_payload = parse_epub(&broken_path, test_book_meta("epub-broken-mid")).unwrap();
        let _ = std::fs::remove_file(&broken_path);

        assert_eq!(broken_payload.html_chapters.len(), 2);
        assert_eq!(broken_payload.toc.len(), 2);
        assert_eq!(broken_payload.sentences.len(), 2);
        assert_eq!(broken_payload.sentences[0].chapter_idx, Some(0));
        assert_eq!(broken_payload.sentences[1].chapter_idx, Some(1));
        assert_eq!(broken_payload.toc[0].sentence_idx, 0);
        assert_eq!(broken_payload.toc[1].sentence_idx, 1);
    }

    #[test]
    fn parse_epub_image_only_cover_advances_chapter_idx_to_one() {
        let epub_path = write_test_epub(
            "image_cover",
            &["cover", "c1"],
            &[
                ("cover", "cover.xhtml"),
                ("c1", "ch1.xhtml"),
            ],
            &[
                (
                    "OEBPS/cover.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><img src="cover.png" alt="Cover"/></body></html>"#,
                ),
                (
                    "OEBPS/ch1.xhtml",
                    br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>First chapter.</p></body></html>"#,
                ),
            ],
        );

        let payload = parse_epub(&epub_path, test_book_meta("epub-image-cover")).unwrap();
        let _ = std::fs::remove_file(&epub_path);

        assert_eq!(payload.html_chapters.len(), 2);
        assert_eq!(payload.toc.len(), 2);
        assert!(payload.html_chapters[0].html.contains("OEBPS/cover.png"));
        assert_eq!(payload.toc[0].sentence_idx, 0);
        assert_eq!(payload.toc[1].sentence_idx, 0);
        assert_eq!(payload.sentences.len(), 1);
        assert_eq!(payload.sentences[0].text, "First chapter.");
        assert_eq!(payload.sentences[0].chapter_idx, Some(1));
    }

    #[test]
    fn parse_epub_case_insensitive_zip_paths_parses_chapters() {
        let epub_path = std::env::temp_dir().join(format!(
            "bookreader_epub_ci_{}.epub",
            uuid::Uuid::new_v4()
        ));
        {
            let f = File::create(&epub_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();

            zw.start_file("meta-inf/container.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();

            zw.start_file("content.opf", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Case Test</dc:title></metadata><manifest><item id="c1" href="OEBPS/Chapter1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            )
            .unwrap();

            zw.start_file("OEBPS/chapter1.xhtml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Case-insensitive lookup succeeded.</p></body></html>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }

        let payload = parse_epub(&epub_path, test_book_meta("epub-ci")).unwrap();
        let _ = std::fs::remove_file(&epub_path);

        assert_eq!(payload.book.title, "Case Test");
        assert_eq!(payload.html_chapters.len(), 1);
        assert_eq!(payload.toc.len(), 1);
        assert_eq!(payload.sentences.len(), 1);
        assert_eq!(payload.sentences[0].text, "Case-insensitive lookup succeeded.");
    }

    #[test]
    fn parse_epub3_nav_xhtml_assigns_toc_and_chapter_titles() {
        let epub_path = std::env::temp_dir().join(format!(
            "bookreader_epub3_nav_{}.epub",
            uuid::Uuid::new_v4()
        ));
        {
            let f = File::create(&epub_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();

            zw.start_file("META-INF/container.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();

            zw.start_file("OEBPS/content.opf", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>EPUB 3 Nav Book</dc:title></metadata><manifest><item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            )
            .unwrap();

            zw.start_file("OEBPS/nav.xhtml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="landmarks"><ol><li><a href="ch1.xhtml">Start</a></li></ol></nav><nav epub:type="toc"><ol><li><a href="ch1.xhtml#sec1">Opening Act</a></li></ol></nav></body></html>"#,
            )
            .unwrap();

            zw.start_file("OEBPS/ch1.xhtml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p id="sec1">The curtain rises.</p></body></html>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }

        let payload = parse_epub(&epub_path, test_book_meta("epub3-nav")).unwrap();
        let _ = std::fs::remove_file(&epub_path);

        assert_eq!(payload.toc.len(), 1);
        assert_eq!(payload.html_chapters.len(), 1);
        assert_eq!(payload.toc[0].title, "Opening Act");
        assert_eq!(payload.html_chapters[0].title, "Opening Act");
        assert_eq!(payload.sentences.len(), 1);
        assert_eq!(payload.sentences[0].text, "The curtain rises.");
    }

    #[test]
    fn sanitize_epub_xhtml_decodes_european_entities() {
        let raw = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>&szlig; &oelig; &OElig; &aelig; &AElig; &atilde; &Atilde; &otilde; &Otilde; &igrave; &ograve; &ugrave; &Auml; &Ouml; &Egrave; &Ecirc; &Acirc; &Ocirc; &Ugrave;</p></body></html>"#;
        let sanitized = sanitize_epub_xhtml_for_xml(raw);
        let doc = Document::parse(&sanitized).expect("sanitized XHTML must parse as strict XML");
        let body = doc.descendants().find(|n| n.tag_name().name() == "body").unwrap();
        assert_eq!(
            collect_text(body),
            "ß œ Œ æ Æ ã Ã õ Õ ì ò ù Ä Ö È Ê Â Ô Ù"
        );
    }
}
