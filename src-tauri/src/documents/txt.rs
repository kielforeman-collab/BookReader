//! Plain `.txt` document parser producing HTML + sentence index + chapter TOC.

use crate::documents::sentence_split::split_sentences;
use crate::models::{BookMeta, ChapterHtml, DocumentPayload, SentenceItem, TocEntry};
use std::path::Path;

pub fn parse_txt(path: &Path, mut book: BookMeta) -> Result<DocumentPayload, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed reading TXT: {e}"))?;
    let raw = decode_txt_bytes(&bytes);
    let raw = raw.as_str();

    let mut sentences: Vec<SentenceItem> = Vec::new();
    let mut toc: Vec<TocEntry> = Vec::new();
    let mut html = String::with_capacity(raw.len() + 4096);
    let mut paragraph_idx = 0usize;
    let mut current_chapter_idx: Option<usize> = None;

    let mut blocks: Vec<String> = Vec::new();
    let mut current_lines: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current_lines.is_empty() {
                blocks.push(current_lines.join(" "));
                current_lines.clear();
            }
        } else {
            current_lines.push(trimmed);
        }
    }
    if !current_lines.is_empty() {
        blocks.push(current_lines.join(" "));
    }

    for cleaned in blocks {
        if cleaned.is_empty() {
            continue;
        }

        let is_heading = is_txt_chapter_heading(&cleaned);
        if is_heading {
            let chap_idx = toc.len();
            toc.push(TocEntry {
                title: cleaned.clone(),
                sentence_idx: sentences.len(),
                page: None,
                level: 1,
            });
            current_chapter_idx = Some(chap_idx);
        }

        let parts = split_sentences(&cleaned);
        if parts.is_empty() {
            continue;
        }

        let tag = if is_heading { "h2" } else { "p" };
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
                paragraph_idx,
                is_paragraph_end: is_para_end,
                is_section_break: is_heading && is_para_end,
                chapter_idx: current_chapter_idx,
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
        paragraph_idx += 1;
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

fn decode_txt_bytes(bytes: &[u8]) -> String {
    let decoded = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16_bytes(rest, false)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16_bytes(rest, true)
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };

    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .strip_prefix('\u{FEFF}')
        .map(str::to_owned)
        .unwrap_or(normalized)
}

fn decode_utf16_bytes(bytes: &[u8], big_endian: bool) -> String {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    let units = chunks.iter().map(|&c| {
        if big_endian {
            u16::from_be_bytes(c)
        } else {
            u16::from_le_bytes(c)
        }
    });
    let mut out: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !remainder.is_empty() {
        out.push(char::REPLACEMENT_CHARACTER);
    }
    out
}

fn is_txt_chapter_heading(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > 90 {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();

    for kw in ["prologue", "epilogue"] {
        if lower.starts_with(kw) {
            return is_prologue_or_epilogue_rest(&trimmed[kw.len()..]);
        }
    }

    for kw in ["chapter", "part", "book"] {
        if let Some(rest) = lower.strip_prefix(kw) {
            if !rest.starts_with(char::is_whitespace) {
                return false;
            }
            return is_numbered_heading_rest(trimmed[kw.len()..].trim_start());
        }
    }

    false
}

fn is_prologue_or_epilogue_rest(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    if rest.starts_with(char::is_whitespace) {
        let after_ws = rest.trim_start();
        if after_ws.is_empty() {
            return true;
        }
        if after_ws.starts_with(':')
            || after_ws.starts_with('-')
            || after_ws.starts_with('–')
            || after_ws.starts_with('—')
        {
            return true;
        }
        return is_numbered_heading_rest(after_ws);
    }
    rest.starts_with(':')
        || rest.starts_with('-')
        || rest.starts_with('–')
        || rest.starts_with('—')
        || rest == "."
}

fn is_numbered_heading_rest(rest: &str) -> bool {
    if rest.is_empty() {
        return false;
    }
    let (token, after) = split_heading_token(rest);
    if !is_heading_number(token) {
        return false;
    }

    let after_ws = after.trim_start();
    if after_ws.is_empty() || after_ws == "." {
        return true;
    }

    if after_ws.starts_with(':') || after_ws.starts_with('–') || after_ws.starts_with('—') {
        return true;
    }

    if let Some(after_dash) = after_ws.strip_prefix('-') {
        let after_dash_ws = after_dash.trim_start();
        if after_dash_ws.is_empty() {
            return true;
        }
        return after_dash.starts_with(char::is_whitespace)
            || after_dash_ws.starts_with(char::is_uppercase);
    }

    if let Some(after_dot) = after_ws.strip_prefix('.') {
        let after_dot_ws = after_dot.trim_start();
        if after_dot_ws.is_empty() {
            return true;
        }
        return !ends_with_sentence_punct(after_dot_ws)
            && after_dot_ws.starts_with(char::is_uppercase);
    }

    !ends_with_sentence_punct(after_ws) && after_ws.starts_with(char::is_uppercase)
}

fn ends_with_sentence_punct(s: &str) -> bool {
    s.ends_with('.') || s.ends_with('!') || s.ends_with('?')
}

fn split_heading_token(rest: &str) -> (&str, &str) {
    let sep_idx = rest
        .find(|c: char| c.is_whitespace() || matches!(c, ':' | '.' | '–' | '—'))
        .unwrap_or(rest.len());
    let candidate = &rest[..sep_idx];
    if let Some(dash_idx) = candidate.find('-')
        && !is_number_word(candidate)
    {
        return (&rest[..dash_idx], &rest[dash_idx..]);
    }
    (&rest[..sep_idx], &rest[sep_idx..])
}

fn is_heading_number(token: &str) -> bool {
    (!token.is_empty() && token.chars().all(|c| c.is_ascii_digit()))
        || is_roman_numeral(token)
        || is_number_word(token)
}

fn is_roman_numeral(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let bytes = token.as_bytes();
    let mut i = 0;
    let eq = |b: u8, c: u8| b.eq_ignore_ascii_case(&c);

    let mut m_count = 0;
    while i < bytes.len() && eq(bytes[i], b'm') && m_count < 3 {
        i += 1;
        m_count += 1;
    }

    if i + 1 < bytes.len()
        && eq(bytes[i], b'c')
        && (eq(bytes[i + 1], b'm') || eq(bytes[i + 1], b'd'))
    {
        i += 2;
    } else {
        if i < bytes.len() && eq(bytes[i], b'd') {
            i += 1;
        }
        let mut c_count = 0;
        while i < bytes.len() && eq(bytes[i], b'c') && c_count < 3 {
            i += 1;
            c_count += 1;
        }
    }

    if i + 1 < bytes.len()
        && eq(bytes[i], b'x')
        && (eq(bytes[i + 1], b'c') || eq(bytes[i + 1], b'l'))
    {
        i += 2;
    } else {
        if i < bytes.len() && eq(bytes[i], b'l') {
            i += 1;
        }
        let mut x_count = 0;
        while i < bytes.len() && eq(bytes[i], b'x') && x_count < 3 {
            i += 1;
            x_count += 1;
        }
    }

    if i + 1 < bytes.len()
        && eq(bytes[i], b'i')
        && (eq(bytes[i + 1], b'x') || eq(bytes[i + 1], b'v'))
    {
        i += 2;
    } else {
        if i < bytes.len() && eq(bytes[i], b'v') {
            i += 1;
        }
        let mut i_count = 0;
        while i < bytes.len() && eq(bytes[i], b'i') && i_count < 3 {
            i += 1;
            i_count += 1;
        }
    }

    i == bytes.len()
}

fn is_number_word(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if let Some((tens, ones)) = lower.split_once('-') {
        return matches!(
            tens,
            "twenty"
                | "thirty"
                | "forty"
                | "fifty"
                | "sixty"
                | "seventy"
                | "eighty"
                | "ninety"
        ) && matches!(
            ones,
            "one"
                | "two"
                | "three"
                | "four"
                | "five"
                | "six"
                | "seven"
                | "eight"
                | "nine"
                | "first"
                | "second"
                | "third"
                | "fourth"
                | "fifth"
                | "sixth"
                | "seventh"
                | "eighth"
                | "ninth"
        );
    }
    matches!(
        lower.as_str(),
        "zero"
            | "one"
            | "two"
            | "three"
            | "four"
            | "five"
            | "six"
            | "seven"
            | "eight"
            | "nine"
            | "ten"
            | "eleven"
            | "twelve"
            | "thirteen"
            | "fourteen"
            | "fifteen"
            | "sixteen"
            | "seventeen"
            | "eighteen"
            | "nineteen"
            | "twenty"
            | "thirty"
            | "forty"
            | "fifty"
            | "sixty"
            | "seventy"
            | "eighty"
            | "ninety"
            | "hundred"
            | "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
            | "sixth"
            | "seventh"
            | "eighth"
            | "ninth"
            | "tenth"
    )
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BookFormat;

    fn test_txt_meta(id: &str) -> BookMeta {
        BookMeta {
            id: id.to_string(),
            title: "Test TXT".to_string(),
            format: BookFormat::Txt,
            ..Default::default()
        }
    }

    fn write_temp_txt(bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "bookreader_txt_test_{}.txt",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn utf16_le_and_be_bom_files_decode_without_replacement_chars() {
        let text = "Chapter 1\r\n\r\nCafé mornings — crisp air. Second sentence!";

        let mut le_bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            le_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let le_path = write_temp_txt(&le_bytes);
        let le_payload = parse_txt(&le_path, test_txt_meta("txt-le")).unwrap();
        let _ = std::fs::remove_file(&le_path);

        assert_eq!(le_payload.toc.len(), 1);
        assert_eq!(le_payload.toc[0].title, "Chapter 1");
        assert_eq!(
            le_payload
                .sentences
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Chapter 1",
                "Café mornings — crisp air.",
                "Second sentence!",
            ]
        );
        assert!(le_payload
            .sentences
            .iter()
            .all(|s| !s.text.contains('\u{FFFD}')));

        let mut be_bytes = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            be_bytes.extend_from_slice(&unit.to_be_bytes());
        }
        let be_path = write_temp_txt(&be_bytes);
        let be_payload = parse_txt(&be_path, test_txt_meta("txt-be")).unwrap();
        let _ = std::fs::remove_file(&be_path);

        assert_eq!(be_payload.toc.len(), 1);
        assert_eq!(be_payload.toc[0].title, "Chapter 1");
        assert_eq!(
            be_payload
                .sentences
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Chapter 1",
                "Café mornings — crisp air.",
                "Second sentence!",
            ]
        );
        assert!(be_payload
            .sentences
            .iter()
            .all(|s| !s.text.contains('\u{FFFD}')));
    }

    #[test]
    fn genuine_chapter_headings_become_h2_and_populate_toc() {
        let content = [
            "Chapter 1",
            "CHAPTER IV: The Storm",
            "Prologue",
            "Epilogue — Years Later",
            "Part II",
            "Book 3: Return",
        ]
        .join("\n\n");

        let path = write_temp_txt(content.as_bytes());
        let payload = parse_txt(&path, test_txt_meta("txt-headings")).unwrap();
        let _ = std::fs::remove_file(&path);

        let expected = vec![
            "Chapter 1",
            "CHAPTER IV: The Storm",
            "Prologue",
            "Epilogue — Years Later",
            "Part II",
            "Book 3: Return",
        ];
        assert_eq!(
            payload.toc.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            expected
        );

        let html = &payload.html_chapters[0].html;
        assert_eq!(html.matches("<h2>").count(), 6);
        assert_eq!(html.matches("<p>").count(), 0);
        for title in expected {
            assert!(
                html.contains(&format!("<h2><span class=\"br-sent\" data-sid="))
                    && html.contains(&escape_html(title)),
                "missing <h2> for {title}"
            );
        }
    }

    #[test]
    fn ordinary_prose_sentences_remain_paragraphs_without_toc() {
        let content = [
            "Book your tickets early.",
            "Part of me wanted to leave.",
            "Prologues are often skipped.",
            "Epilogues rarely satisfy.",
            "Chapter titles are hard to write.",
            "Book I read yesterday.",
            "Part 1 of the plan failed.",
        ]
        .join("\n\n");

        let path = write_temp_txt(content.as_bytes());
        let payload = parse_txt(&path, test_txt_meta("txt-prose")).unwrap();
        let _ = std::fs::remove_file(&path);

        assert!(
            payload.toc.is_empty(),
            "expected empty TOC, got {:?}",
            payload.toc
        );
        let html = &payload.html_chapters[0].html;
        assert_eq!(html.matches("<h2>").count(), 0);
        assert_eq!(html.matches("<p>").count(), 7);
    }
}
