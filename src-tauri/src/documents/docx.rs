//! `.docx` Word document parser preserving inline images, headings TOC, and tables.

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

pub fn parse_docx(path: &Path, mut book: BookMeta) -> Result<DocumentPayload, String> {
    let file = File::open(path).map_err(|e| format!("Failed opening DOCX: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid DOCX zip archive: {e}"))?;

    let rels = read_rels(&mut archive);
    let doc_xml = read_zip_string(&mut archive, "word/document.xml")?;
    let doc = Document::parse(&doc_xml).map_err(|e| format!("Failed parsing DOCX XML: {e}"))?;

    let mut sentences: Vec<SentenceItem> = Vec::new();
    let mut toc: Vec<TocEntry> = Vec::new();
    let mut html = String::with_capacity(doc_xml.len().min(512 * 1024));
    let mut paragraph_idx = 0usize;
    let mut current_chapter_idx: Option<usize> = None;

    if let Some(body) = doc.descendants().find(|n| n.tag_name().name() == "body") {
        walk_docx_blocks(
            body,
            &book.id,
            &rels,
            &mut sentences,
            &mut toc,
            &mut html,
            &mut paragraph_idx,
            &mut current_chapter_idx,
        );
    }

    book.total_sentences = sentences.len();
    book.total_words = sentences
        .iter()
        .map(|s| s.text.split_whitespace().count())
        .sum();

    Ok(DocumentPayload {
        book: book.clone(),
        sentences,
        toc,
        html_chapters: vec![ChapterHtml {
            title: book.title,
            html,
        }],
    })
}

#[allow(clippy::too_many_arguments)]
fn walk_docx_blocks(
    container: Node,
    book_id: &str,
    rels: &HashMap<String, String>,
    sentences: &mut Vec<SentenceItem>,
    toc: &mut Vec<TocEntry>,
    html: &mut String,
    paragraph_idx: &mut usize,
    current_chapter_idx: &mut Option<usize>,
) {
    for child in container.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "p" => {
                render_paragraph(
                    child,
                    book_id,
                    rels,
                    sentences,
                    toc,
                    html,
                    paragraph_idx,
                    current_chapter_idx,
                );
            }
            "tbl" => {
                html.push_str("<div class=\"br-table-wrap\"><table>");
                for row in child.children().filter(|n| n.tag_name().name() == "tr") {
                    html.push_str("<tr>");
                    for cell in row.children().filter(|n| n.tag_name().name() == "tc") {
                        html.push_str("<td>");
                        walk_docx_blocks(
                            cell,
                            book_id,
                            rels,
                            sentences,
                            toc,
                            html,
                            paragraph_idx,
                            current_chapter_idx,
                        );
                        html.push_str("</td>");
                    }
                    html.push_str("</tr>");
                }
                html.push_str("</table></div>\n");
            }
            "sdt" => {
                for sdt_content in child.children().filter(|n| n.tag_name().name() == "sdtContent") {
                    walk_docx_blocks(
                        sdt_content,
                        book_id,
                        rels,
                        sentences,
                        toc,
                        html,
                        paragraph_idx,
                        current_chapter_idx,
                    );
                }
            }
            _ => {}
        }
    }
}

fn collect_docx_paragraph_nodes(
    node: Node,
    book_id: &str,
    rels: &HashMap<String, String>,
    text_buf: &mut String,
    image_urls: &mut Vec<String>,
) {
    if !node.is_element() {
        return;
    }
    match node.tag_name().name() {
        "AlternateContent" => {
            if let Some(choice) = node.children().find(|n| n.tag_name().name() == "Choice") {
                collect_docx_paragraph_nodes(choice, book_id, rels, text_buf, image_urls);
            } else if let Some(fallback) =
                node.children().find(|n| n.tag_name().name() == "Fallback")
            {
                collect_docx_paragraph_nodes(fallback, book_id, rels, text_buf, image_urls);
            }
            return;
        }
        "t" => {
            if let Some(t) = node.text() {
                text_buf.push_str(t);
            }
        }
        "tab" | "br" | "cr" => text_buf.push(' '),
        "noBreakHyphen" => text_buf.push('-'),
        "blip" => {
            let target = node
                .attributes()
                .find(|a| a.name() == "embed")
                .and_then(|a| rels.get(a.value()))
                .or_else(|| {
                    node.attributes()
                        .find(|a| a.name() == "link")
                        .and_then(|a| rels.get(a.value()))
                });
            if let Some(target) = target {
                push_docx_image_url(book_id, target, image_urls);
            }
        }
        "imagedata" => {
            if let Some(rid) = node
                .attributes()
                .find(|a| a.name() == "id")
                .map(|a| a.value())
                && let Some(target) = rels.get(rid)
            {
                push_docx_image_url(book_id, target, image_urls);
            }
        }
        _ => {}
    }

    for child in node.children() {
        collect_docx_paragraph_nodes(child, book_id, rels, text_buf, image_urls);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_paragraph(
    p: Node,
    book_id: &str,
    rels: &HashMap<String, String>,
    sentences: &mut Vec<SentenceItem>,
    toc: &mut Vec<TocEntry>,
    html: &mut String,
    paragraph_idx: &mut usize,
    current_chapter_idx: &mut Option<usize>,
) {
    let heading_level = detect_heading_level(p);
    let mut text_buf = String::new();
    let mut image_urls = Vec::new();

    collect_docx_paragraph_nodes(p, book_id, rels, &mut text_buf, &mut image_urls);

    for img_url in &image_urls {
        html.push_str(&format!(
            "<figure class=\"br-figure\"><img src=\"{}\" alt=\"Document image\" loading=\"lazy\" decoding=\"async\"/></figure>\n",
            escape_html(img_url)
        ));
    }

    let cleaned = text_buf.trim();
    if cleaned.is_empty() {
        return;
    }

    if let Some(lvl) = heading_level {
        let chap_idx = toc.len();
        toc.push(TocEntry {
            title: cleaned.to_string(),
            sentence_idx: sentences.len(),
            page: None,
            level: lvl,
        });
        *current_chapter_idx = Some(chap_idx);
    }

    let tag = match heading_level {
        Some(1) => "h1",
        Some(2) => "h2",
        Some(3) => "h3",
        Some(_) => "h4",
        None => "p",
    };

    let parts = split_sentences(cleaned);
    if parts.is_empty() {
        return;
    }

    html.push('<');
    html.push_str(tag);
    html.push('>');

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
            is_section_break: heading_level.is_some() && is_para_end,
            chapter_idx: *current_chapter_idx,
        });

        if idx > 0 {
            html.push(' ');
        }
        html.push_str(&format!(
            r#"<span class="br-sent" data-sid="{sid}">{}</span>"#,
            escape_html(&sent)
        ));
    }

    html.push_str("</");
    html.push_str(tag);
    html.push_str(">\n");
    *paragraph_idx += 1;
}

fn detect_heading_level(p: Node) -> Option<usize> {
    let p_style = p
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "pPr")
        .and_then(|p_pr| {
            p_pr.children()
                .find(|n| n.is_element() && n.tag_name().name() == "pStyle")
        })
        .and_then(|n| n.attributes().find(|a| a.name() == "val").map(|a| a.value()))?;
    let lower = p_style.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("heading") {
        rest.trim().parse::<usize>().ok().map(|n| n.clamp(1, 6))
    } else if lower == "title" {
        Some(1)
    } else {
        None
    }
}

fn push_docx_image_url(book_id: &str, target: &str, image_urls: &mut Vec<String>) {
    if is_external_word_target(target) {
        return;
    }
    let zip_path = normalize_word_target(target);
    if !zip_path.is_empty() {
        image_urls.push(media_url("docx", book_id, &zip_path));
    }
}

fn is_external_word_target(target: &str) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn read_rels(archive: &mut ZipArchive<File>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(rels_xml) = read_zip_string(archive, "word/_rels/document.xml.rels") else {
        return map;
    };
    let Ok(doc) = Document::parse(&rels_xml) else {
        return map;
    };
    for node in doc
        .descendants()
        .filter(|n| n.tag_name().name() == "Relationship")
    {
        if node
            .attribute("TargetMode")
            .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("external"))
        {
            continue;
        }
        if let (Some(id), Some(target)) = (node.attribute("Id"), node.attribute("Target"))
            && !is_external_word_target(target)
        {
            map.insert(id.to_string(), target.to_string());
        }
    }
    map
}

fn normalize_word_target(target: &str) -> String {
    let slash = target.trim().replace('\\', "/");
    let mut trimmed = slash.as_str();
    while let Some(rest) = trimmed
        .strip_prefix('/')
        .or_else(|| trimmed.strip_prefix("./"))
    {
        trimmed = rest;
    }
    if trimmed.is_empty() {
        return String::new();
    }

    let mut stack: Vec<&str> = if trimmed.starts_with("word/") {
        Vec::new()
    } else {
        vec!["word"]
    };

    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    stack.join("/")
}

pub(crate) fn read_zip_string(archive: &mut ZipArchive<File>, name: &str) -> Result<String, String> {
    const MAX_ZIP_XML_BYTES: usize = 32 * 1024 * 1024;
    let entry = archive
        .by_name(name)
        .map_err(|e| format!("Missing archive entry {name}: {e}"))?;
    let mut buf = Vec::new();
    entry
        .take((MAX_ZIP_XML_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed reading {name}: {e}"))?;
    if buf.len() > MAX_ZIP_XML_BYTES {
        return Err(format!("Archive entry {name} exceeds maximum allowed size"));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BookFormat;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn write_test_docx(rels_xml: Option<&str>, document_xml: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "bookreader_docx_test_{}.docx",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        if let Some(rels) = rels_xml {
            zw.start_file("word/_rels/document.xml.rels", opts).unwrap();
            zw.write_all(rels.as_bytes()).unwrap();
        }
        zw.start_file("word/document.xml", opts).unwrap();
        zw.write_all(document_xml.as_bytes()).unwrap();
        zw.finish().unwrap();
        path
    }

    fn test_docx_meta(id: &str) -> BookMeta {
        BookMeta {
            id: id.to_string(),
            title: "Test DOCX".to_string(),
            format: BookFormat::Docx,
            ..Default::default()
        }
    }

    #[test]
    fn nested_textbox_heading_does_not_promote_outer_paragraph() {
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body>
            <w:p>
              <w:r>
                <w:txbxContent>
                  <w:p>
                    <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
                    <w:r><w:t>Box</w:t></w:r>
                  </w:p>
                </w:txbxContent>
              </w:r>
            </w:p>
            <w:p>
              <w:pPr><w:pStyle w:val="Heading2"/></w:pPr>
              <w:r><w:t>Direct Section</w:t></w:r>
            </w:p>
          </w:body>
        </w:document>"#;

        let path = write_test_docx(None, doc_xml);
        let payload = parse_docx(&path, test_docx_meta("docx-heading")).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(payload.toc.len(), 1);
        assert_eq!(payload.toc[0].title, "Direct Section");
        assert_eq!(payload.toc[0].level, 2);
        assert_eq!(payload.toc[0].sentence_idx, 1);

        let html = &payload.html_chapters[0].html;
        assert!(html.contains("<p><span class=\"br-sent\" data-sid=\"0\">Box</span></p>"));
        assert!(html.contains("<h2><span class=\"br-sent\" data-sid=\"1\">Direct Section</span></h2>"));
        assert!(!html.contains("<h1>"));
    }

    #[test]
    fn normalize_word_target_and_skip_external_image_rels() {
        assert_eq!(normalize_word_target(r"media\pic.png"), "word/media/pic.png");
        assert_eq!(normalize_word_target(r"media\\pic.png"), "word/media/pic.png");
        assert_eq!(normalize_word_target("./media/pic.png"), "word/media/pic.png");
        assert_eq!(normalize_word_target("/word/media/pic.png"), "word/media/pic.png");
        assert_eq!(normalize_word_target("../media/pic.png"), "media/pic.png");

        let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media\pic1.png"/>
          <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="./media/pic2.png"/>
          <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="/word/media/pic3.png"/>
          <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://example.com/ext.png" TargetMode="External"/>
          <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="http://example.com/http.png"/>
          <Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://example.com/https.png"/>
          <Relationship Id="rId7" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/ext_mode.png" TargetMode="External"/>
        </Relationships>"#;

        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                    xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                    xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
                    xmlns:v="urn:schemas-microsoft-com:vml">
          <w:body>
            <w:p>
              <w:r>
                <a:blip r:embed="rId1"/>
                <a:blip r:link="rId2"/>
                <v:imagedata r:id="rId3"/>
                <a:blip r:link="rId4"/>
                <a:blip r:embed="rId5"/>
                <v:imagedata r:id="rId6"/>
                <a:blip r:embed="rId7"/>
                <w:t>Images paragraph.</w:t>
              </w:r>
            </w:p>
          </w:body>
        </w:document>"#;

        let path = write_test_docx(Some(rels_xml), doc_xml);
        let payload = parse_docx(&path, test_docx_meta("docx-rels")).unwrap();
        let _ = std::fs::remove_file(&path);

        let html = &payload.html_chapters[0].html;
        assert_eq!(html.matches("<figure class=\"br-figure\">").count(), 3);
        assert!(html.contains(&media_url("docx", "docx-rels", "word/media/pic1.png")));
        assert!(html.contains(&media_url("docx", "docx-rels", "word/media/pic2.png")));
        assert!(html.contains(&media_url("docx", "docx-rels", "word/media/pic3.png")));
        assert!(!html.contains("example.com"));
        assert!(!html.contains("ext_mode.png"));
    }

    #[test]
    fn inline_cr_and_no_break_hyphen_join_text_cleanly() {
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body>
            <w:p><w:r><w:t>line one</w:t><w:cr/><w:t>line two</w:t></w:r></w:p>
            <w:p><w:r><w:t>co</w:t><w:noBreakHyphen/><w:t>op</w:t></w:r></w:p>
          </w:body>
        </w:document>"#;

        let path = write_test_docx(None, doc_xml);
        let payload = parse_docx(&path, test_docx_meta("docx-breaks")).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(payload.sentences.len(), 2);
        assert_eq!(payload.sentences[0].text, "line one line two");
        assert_eq!(payload.sentences[1].text, "co-op");
    }
}
