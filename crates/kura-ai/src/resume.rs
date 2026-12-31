//! Hardened local resume extraction (PDF/DOCX/TXT) and `resume.json` persistence.
//!
//! Mirrors `src/boss_cli/resume.py` with strict resource bounds against zip bombs,
//! XML entity/DTD attacks, nested-textbox quadratic expansion, and encrypted/oversized PDFs.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::Utc;
use lopdf::{Document, Object, ObjectId};
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::NsReader;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;
use zip::ZipArchive;

use crate::source_text::{py_json_dumps, sha256_hex};

pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_RESUME_JSON_BYTES: u64 = 1024 * 1024;
pub const MAX_TEXT_CHARS: usize = 60_000;
pub const MAX_DOCX_PARTS: usize = 2048;
pub const MAX_DOCX_XML_PARTS: usize = 128;
pub const MAX_DOCX_TOTAL_UNCOMPRESSED: u64 = 50 * 1024 * 1024;
pub const MAX_DOCX_XML_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_DOCX_TOTAL_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_DOCX_XML_DEPTH: usize = 64;
pub const MAX_DOCX_XML_ELEMENTS: usize = 100_000;
pub const MAX_DOCX_TOTAL_XML_ELEMENTS: usize = 200_000;
pub const MAX_PDF_PAGES: usize = 50;
pub const MAX_PDF_PAGE_TREE_ENTRIES: usize = 1000;
pub const MAX_PDF_PAGE_TREE_DEPTH: usize = 25;
pub const MAX_PDF_STREAM_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_PDF_TOTAL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PDF_FILTERS: usize = 8;

const WORD_NS: &[u8] = b"http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const PDF_COMPLEXITY_ERROR: &str =
    "PDF 内容过于复杂或结构异常，已停止解析；请另存为文本版 PDF、DOCX 或 TXT";
const TEXT_TOO_LONG_ERROR: &str = "简历正文超过 60,000 字，请精简后上传；原文未截断";

#[derive(Debug, Error)]
#[error("{0}")]
pub struct ResumeError(pub String);

impl ResumeError {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

/// Remove ASCII control chars (except `\t`, `\n`), normalize CRLF/CR, rstrip lines, and enforce bounds.
pub fn clean_text(text: &str) -> Result<String, ResumeError> {
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if (code <= 0x08) || code == 0x0b || code == 0x0c || (0x0e..=0x1f).contains(&code) {
            continue;
        }
        cleaned.push(ch);
    }
    let normalized = cleaned.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').map(|line| line.trim_end()).collect();
    let result = lines.join("\n").trim().to_string();
    if result.is_empty() {
        return Err(ResumeError::new(
            "未提取到简历正文；扫描件请先转成文字，或直接粘贴正文",
        ));
    }
    if result.chars().count() > MAX_TEXT_CHARS {
        return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
    }
    Ok(result)
}

/// Extract text from a `.pdf`, `.docx`, `.md`, or `.txt` file up to 10 MiB and 60,000 characters.
pub fn extract_resume(path: &Path) -> Result<String, ResumeError> {
    let source_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let meta = std::fs::metadata(path)
        .map_err(|_| ResumeError::new("请选择不超过 10 MB 的简历文件"))?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        return Err(ResumeError::new("请选择不超过 10 MB 的简历文件"));
    }
    let data = std::fs::read(path)
        .map_err(|_| ResumeError::new("无法解析简历，请确认文件完整，或另存为 PDF、DOCX、MD、TXT"))?;
    extract_resume_bytes(source_name, &data)
}

/// Extract text from raw in-memory bytes for `.pdf`, `.docx`, `.md`, or `.txt`.
pub fn extract_resume_bytes(source_name: &str, data: &[u8]) -> Result<String, ResumeError> {
    let ext = Path::new(source_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "pdf" | "docx" | "md" | "txt") {
        return Err(ResumeError::new(
            "支持 PDF、DOCX、MD 和 TXT；旧版 DOC 请另存为 DOCX",
        ));
    }
    if data.is_empty() {
        return Err(ResumeError::new(
            "未提取到简历正文；扫描件请先转成文字，或直接粘贴正文",
        ));
    }
    if data.len() > MAX_FILE_BYTES {
        return Err(ResumeError::new("简历文件超过 10 MB"));
    }
    let raw = match ext.as_str() {
        "pdf" => extract_pdf(data)?,
        "docx" => extract_docx(data)?,
        "md" | "txt" => extract_txt(data)?,
        _ => unreachable!(),
    };
    clean_text(&raw)
}

/// Strict, bounded standard Base64 decoder (zero external crate) capped at `MAX_FILE_BYTES`.
pub fn decode_base64_strict(raw: &str) -> Result<Vec<u8>, ResumeError> {
    let max_encoded = (MAX_FILE_BYTES / 3 + 2) * 4;
    let bytes: Vec<u8> = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() || bytes.len() > max_encoded || bytes.len() % 4 != 0 {
        return Err(ResumeError::new("上传的简历数据格式无效或超过 10 MB"));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let val = |c: u8| -> Result<u8, ResumeError> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(ResumeError::new("上传的简历数据格式无效")),
        }
    };
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (idx + 1) * 4 == bytes.len();
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(ResumeError::new("上传的简历数据格式无效"));
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(ResumeError::new("上传的简历数据格式无效"));
            }
            let c = val(chunk[2])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = val(chunk[2])?;
            let d = val(chunk[3])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
        if out.len() > MAX_FILE_BYTES {
            return Err(ResumeError::new("简历文件超过 10 MB"));
        }
    }
    Ok(out)
}

/// Decode TXT supporting UTF-16 LE/BE BOM, UTF-8 (with optional BOM), and GB18030 fallback.
pub fn extract_txt(data: &[u8]) -> Result<String, ResumeError> {
    if data.len() > MAX_FILE_BYTES {
        return Err(ResumeError::new("简历文件超过 10 MB"));
    }
    if data.starts_with(&[0xff, 0xfe]) {
        let (cow, had_errors) = encoding_rs::UTF_16LE.decode_with_bom_removal(data);
        if had_errors {
            return Err(ResumeError::new(
                "无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT",
            ));
        }
        return Ok(cow.into_owned());
    }
    if data.starts_with(&[0xfe, 0xff]) {
        let (cow, had_errors) = encoding_rs::UTF_16BE.decode_with_bom_removal(data);
        if had_errors {
            return Err(ResumeError::new(
                "无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT",
            ));
        }
        return Ok(cow.into_owned());
    }
    if let Ok(utf8) = std::str::from_utf8(data) {
        return Ok(utf8.strip_prefix('\u{feff}').unwrap_or(utf8).to_string());
    }
    let (cow, _, had_errors) = encoding_rs::GB18030.decode(data);
    if had_errors {
        return Err(ResumeError::new(
            "无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT",
        ));
    }
    Ok(cow.into_owned())
}

/// Extract text from a PDF enforcing encryption, page count, page-tree depth, and stream limits.
pub fn extract_pdf(data: &[u8]) -> Result<String, ResumeError> {
    if data.len() > MAX_FILE_BYTES {
        return Err(ResumeError::new("简历文件超过 10 MB"));
    }
    let doc = Document::load_mem(data).map_err(|err| {
        let msg = err.to_string().to_ascii_lowercase();
        if msg.contains("encrypt") || msg.contains("password") {
            ResumeError::new("PDF 已加密，请上传解除密码后的副本")
        } else {
            ResumeError::new("无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT")
        }
    })?;
    if doc.is_encrypted() || doc.trailer.has(b"Encrypt") {
        return Err(ResumeError::new("PDF 已加密，请上传解除密码后的副本"));
    }

    // Validate page tree depth and entry count before enumerating pages.
    validate_pdf_page_tree(&doc)?;

    let pages: BTreeMap<u32, ObjectId> = doc.get_pages();
    if pages.len() > MAX_PDF_PAGES {
        return Err(ResumeError::new("PDF 超过 50 页，请上传简历正文部分"));
    }

    // Validate raw stream lengths and filter chain lengths before decompression.
    let mut total_bytes: usize = 0;
    for &page_id in pages.values() {
        let content_ids = doc.get_page_contents(page_id);
        for cid in content_ids {
            if let Ok(stream) = doc.get_object(cid).and_then(Object::as_stream) {
                if stream.content.len() > MAX_FILE_BYTES {
                    return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                }
                if let Ok(filter_obj) = stream.dict.get(b"Filter") {
                    if let Ok(arr) = filter_obj.as_array() {
                        if arr.len() > MAX_PDF_FILTERS {
                            return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                        }
                    }
                }
                if let Ok(declared) = stream.dict.get(b"Length").and_then(Object::as_i64) {
                    if declared < 0 || declared as usize > MAX_FILE_BYTES {
                        return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                    }
                }
                let single_filter_name = stream.dict.get(b"Filter").ok().and_then(|obj| {
                    obj.as_name().ok().or_else(|| {
                        obj.as_array()
                            .ok()
                            .filter(|arr| arr.len() == 1)
                            .and_then(|arr| arr[0].as_name().ok())
                    })
                });
                let decoded_len = if let Some(b"FlateDecode" | b"Fl") = single_filter_name {
                    let mut decoder = flate2::read::ZlibDecoder::new(stream.content.as_slice());
                    let mut limited = Vec::new();
                    let cap = (MAX_PDF_STREAM_BYTES as u64) + 1;
                    if decoder
                        .by_ref()
                        .take(cap)
                        .read_to_end(&mut limited)
                        .is_err()
                    {
                        return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                    }
                    if limited.len() > MAX_PDF_STREAM_BYTES {
                        return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                    }
                    limited.len()
                } else if stream.dict.has(b"Filter") {
                    match stream.decompressed_content() {
                        Ok(bytes) => bytes.len(),
                        Err(_) => return Err(ResumeError::new(PDF_COMPLEXITY_ERROR)),
                    }
                } else {
                    stream.content.len()
                };
                if decoded_len > MAX_PDF_STREAM_BYTES {
                    return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                }
                total_bytes = total_bytes.saturating_add(decoded_len);
                if total_bytes > MAX_PDF_TOTAL_BYTES {
                    return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
                }
            }
        }
    }

    let mut page_texts = Vec::with_capacity(pages.len());
    let mut total_chars = 0usize;
    for &page_num in pages.keys() {
        let text = doc
            .extract_text(&[page_num])
            .map_err(|_| ResumeError::new("无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT"))?;
        total_chars = total_chars.saturating_add(text.chars().count());
        if total_chars > MAX_TEXT_CHARS {
            return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
        }
        page_texts.push(text);
    }
    Ok(page_texts.join("\n"))
}

fn validate_pdf_page_tree(doc: &Document) -> Result<(), ResumeError> {
    let catalog = doc
        .catalog()
        .map_err(|_| ResumeError::new(PDF_COMPLEXITY_ERROR))?;
    let pages_id = catalog
        .get(b"Pages")
        .and_then(Object::as_reference)
        .map_err(|_| ResumeError::new(PDF_COMPLEXITY_ERROR))?;
    let mut stack: Vec<(ObjectId, usize)> = vec![(pages_id, 1)];
    let mut visited = HashSet::new();
    let mut entries = 0usize;
    while let Some((id, depth)) = stack.pop() {
        if depth > MAX_PDF_PAGE_TREE_DEPTH || !visited.insert(id) {
            return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
        }
        entries += 1;
        if entries > MAX_PDF_PAGE_TREE_ENTRIES {
            return Err(ResumeError::new(PDF_COMPLEXITY_ERROR));
        }
        let Ok(dict) = doc.get_dictionary(id) else {
            continue;
        };
        if let Ok(kids) = dict.get(b"Kids").and_then(Object::as_array) {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    stack.push((kid_id, depth + 1));
                }
            }
        }
    }
    Ok(())
}

/// Decode XML bytes into UTF-8 honoring BOM and `encoding="..."` declarations so
/// UTF-16/legacy-encoded XML cannot smuggle a `<!DOCTYPE>` past the DTD rejection check.
fn decode_xml_to_utf8(raw: &[u8]) -> Result<String, ResumeError> {
    if raw.starts_with(&[0xff, 0xfe]) {
        let (cow, had_errors) = encoding_rs::UTF_16LE.decode_with_bom_removal(raw);
        if had_errors {
            return Err(ResumeError::new("DOCX 包含无法解析的 XML 编码"));
        }
        return Ok(cow.into_owned());
    }
    if raw.starts_with(&[0xfe, 0xff]) {
        let (cow, had_errors) = encoding_rs::UTF_16BE.decode_with_bom_removal(raw);
        if had_errors {
            return Err(ResumeError::new("DOCX 包含无法解析的 XML 编码"));
        }
        return Ok(cow.into_owned());
    }
    if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
        return std::str::from_utf8(&raw[3..])
            .map(|s| s.to_string())
            .map_err(|_| ResumeError::new("DOCX 包含无法解析的 XML 编码"));
    }
    // Check UTF-16 without BOM heuristic (XML always starts with `<` = 0x3C).
    if raw.len() >= 4 && raw[0] == 0x3c && raw[1] == 0x00 && raw[2] == 0x3f && raw[3] == 0x00 {
        let (cow, had_errors) = encoding_rs::UTF_16LE.decode_without_bom_handling(raw);
        if had_errors {
            return Err(ResumeError::new("DOCX 包含无法解析的 XML 编码"));
        }
        return Ok(cow.into_owned());
    }
    if raw.len() >= 4 && raw[0] == 0x00 && raw[1] == 0x3c && raw[2] == 0x00 && raw[3] == 0x3f {
        let (cow, had_errors) = encoding_rs::UTF_16BE.decode_without_bom_handling(raw);
        if had_errors {
            return Err(ResumeError::new("DOCX 包含无法解析的 XML 编码"));
        }
        return Ok(cow.into_owned());
    }
    std::str::from_utf8(raw)
        .map(|s| s.to_string())
        .map_err(|_| ResumeError::new("DOCX 包含无法解析的 XML 编码"))
}

/// Extract paragraphs from a DOCX archive with strict zip-bomb, duplicate-entry, DTD,
/// depth, element-count, and O(N) non-quadratic nested-textbox parsing guards.
pub fn extract_docx(data: &[u8]) -> Result<String, ResumeError> {
    if data.len() > MAX_FILE_BYTES {
        return Err(ResumeError::new("简历文件超过 10 MB"));
    }
    let cursor = std::io::Cursor::new(data);
    let mut archive = ZipArchive::new(cursor)
        .map_err(|_| ResumeError::new("无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT"))?;

    if archive.len() > MAX_DOCX_PARTS {
        return Err(ResumeError::new(
            "DOCX 结构过于复杂，请精简后上传或另存为 TXT",
        ));
    }

    let part_re = Regex::new(r"^word/(document|header\d+|footer\d+)\.xml$").expect("valid regex");
    let mut seen_names = HashSet::with_capacity(archive.len());
    let mut total_uncompressed: u64 = 0;
    let mut parts: Vec<(usize, String, u64)> = Vec::new();
    let mut has_document = false;

    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| ResumeError::new("DOCX 结构重复或异常，请重新另存为 DOCX 或 TXT"))?;
        let name = entry.name().to_string();
        let folded = name.to_lowercase();
        if !seen_names.insert(folded) {
            return Err(ResumeError::new(
                "DOCX 结构重复或异常，请重新另存为 DOCX 或 TXT",
            ));
        }
        total_uncompressed = total_uncompressed.saturating_add(entry.size());
        if total_uncompressed > MAX_DOCX_TOTAL_UNCOMPRESSED {
            return Err(ResumeError::new(
                "DOCX 解压后过大，请精简图片或另存为 TXT",
            ));
        }
        if part_re.is_match(&name) {
            if name == "word/document.xml" {
                has_document = true;
            }
            parts.push((i, name, entry.size()));
        }
    }

    if !has_document {
        return Err(ResumeError::new("DOCX 缺少文档正文，请重新另存"));
    }
    if parts.len() > MAX_DOCX_XML_PARTS {
        return Err(ResumeError::new(
            "DOCX 结构过于复杂，请精简后上传或另存为 TXT",
        ));
    }
    let mut declared_xml_total: u64 = 0;
    for &(_, _, size) in &parts {
        if size > MAX_DOCX_XML_BYTES as u64 {
            return Err(ResumeError::new("DOCX 正文过大，请精简后上传"));
        }
        declared_xml_total = declared_xml_total.saturating_add(size);
        if declared_xml_total > MAX_DOCX_TOTAL_XML_BYTES as u64 {
            return Err(ResumeError::new("DOCX 正文过大，请精简后上传"));
        }
    }

    // Sort: headers first, then document, then footers, then filename.
    parts.sort_by(|a, b| {
        let ka = (!a.1.contains("header"), a.1.contains("footer"), a.1.as_str());
        let kb = (!b.1.contains("header"), b.1.contains("footer"), b.1.as_str());
        ka.cmp(&kb)
    });

    let mut paragraphs: Vec<String> = Vec::new();
    let mut text_size: usize = 0;
    let mut total_xml_bytes: usize = 0;
    let mut total_elements: usize = 0;

    for (idx, _name, _declared_size) in parts {
        let entry = archive
            .by_index(idx)
            .map_err(|_| ResumeError::new("无法读取 DOCX 部件，请重新另存"))?;
        let mut raw = Vec::new();
        // Bound actual decompression even if the central directory lies about `file_size`.
        let limit = (MAX_DOCX_XML_BYTES as u64) + 1;
        entry
            .take(limit)
            .read_to_end(&mut raw)
            .map_err(|_| ResumeError::new("DOCX 正文读取失败，请重新另存"))?;
        if raw.len() > MAX_DOCX_XML_BYTES {
            return Err(ResumeError::new("DOCX 正文过大，请精简后上传"));
        }
        total_xml_bytes = total_xml_bytes.saturating_add(raw.len());
        if total_xml_bytes > MAX_DOCX_TOTAL_XML_BYTES {
            return Err(ResumeError::new("DOCX 正文过大，请精简后上传"));
        }

        let xml_str = decode_xml_to_utf8(&raw)?;
        parse_docx_part(
            &xml_str,
            &mut paragraphs,
            &mut text_size,
            &mut total_elements,
        )?;
    }

    Ok(paragraphs.join("\n"))
}

fn is_word_local(resolve: &ResolveResult<'_>, local: &[u8], expected: &[u8]) -> bool {
    local == expected && matches!(resolve, ResolveResult::Bound(ns) if ns.as_ref() == WORD_NS)
}

fn append_fragment(
    paragraphs: &mut [String],
    para_idx: usize,
    fragment: &str,
    text_size: &mut usize,
) -> Result<(), ResumeError> {
    let added = fragment.chars().count();
    *text_size = text_size.saturating_add(added);
    if *text_size > MAX_TEXT_CHARS {
        return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
    }
    paragraphs[para_idx].push_str(fragment);
    Ok(())
}

fn parse_docx_part(
    xml: &str,
    paragraphs: &mut Vec<String>,
    text_size: &mut usize,
    total_elements: &mut usize,
) -> Result<(), ResumeError> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = true;

    let mut depth: usize = 0;
    let mut part_elements: usize = 0;
    // Stack of open `<w:p>` entries: (paragraph index in `paragraphs`, nested `<w:t>` count).
    let mut para_stack: Vec<(usize, usize)> = Vec::new();
    // Track open elements that were `<w:p>` so `Event::End` pops `para_stack` accurately.
    let mut elem_is_para: Vec<bool> = Vec::new();
    let mut elem_is_t: Vec<bool> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_resolved_event_into(&mut buf) {
            Ok((_, Event::DocType(_))) => {
                return Err(ResumeError::new("DOCX 包含不支持的 XML 声明，请重新另存"));
            }
            Ok((ns, Event::Start(e))) => {
                depth += 1;
                part_elements += 1;
                *total_elements += 1;
                if depth > MAX_DOCX_XML_DEPTH
                    || part_elements > MAX_DOCX_XML_ELEMENTS
                    || *total_elements > MAX_DOCX_TOTAL_XML_ELEMENTS
                {
                    return Err(ResumeError::new(
                        "DOCX 结构过于复杂，请精简后上传或另存为 TXT",
                    ));
                }
                let local = e.local_name();
                let is_p = is_word_local(&ns, local.as_ref(), b"p");
                let is_t = is_word_local(&ns, local.as_ref(), b"t");
                let is_br = is_word_local(&ns, local.as_ref(), b"br");
                let is_tab = is_word_local(&ns, local.as_ref(), b"tab");

                if is_p {
                    if !paragraphs.is_empty() {
                        *text_size = text_size.saturating_add(1);
                        if *text_size > MAX_TEXT_CHARS {
                            return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
                        }
                    }
                    let idx = paragraphs.len();
                    paragraphs.push(String::new());
                    para_stack.push((idx, 0));
                } else if is_t {
                    if let Some(top) = para_stack.last_mut() {
                        top.1 += 1;
                    }
                } else if is_br {
                    if let Some(&(idx, _)) = para_stack.last() {
                        append_fragment(paragraphs, idx, "\n", text_size)?;
                    }
                } else if is_tab {
                    if let Some(&(idx, _)) = para_stack.last() {
                        append_fragment(paragraphs, idx, "\t", text_size)?;
                    }
                }
                elem_is_para.push(is_p);
                elem_is_t.push(is_t);
            }
            Ok((ns, Event::Empty(e))) => {
                part_elements += 1;
                *total_elements += 1;
                if depth + 1 > MAX_DOCX_XML_DEPTH
                    || part_elements > MAX_DOCX_XML_ELEMENTS
                    || *total_elements > MAX_DOCX_TOTAL_XML_ELEMENTS
                {
                    return Err(ResumeError::new(
                        "DOCX 结构过于复杂，请精简后上传或另存为 TXT",
                    ));
                }
                let local = e.local_name();
                if is_word_local(&ns, local.as_ref(), b"p") {
                    if !paragraphs.is_empty() {
                        *text_size = text_size.saturating_add(1);
                        if *text_size > MAX_TEXT_CHARS {
                            return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
                        }
                    }
                    paragraphs.push(String::new());
                } else if is_word_local(&ns, local.as_ref(), b"br") {
                    if let Some(&(idx, _)) = para_stack.last() {
                        append_fragment(paragraphs, idx, "\n", text_size)?;
                    }
                } else if is_word_local(&ns, local.as_ref(), b"tab") {
                    if let Some(&(idx, _)) = para_stack.last() {
                        append_fragment(paragraphs, idx, "\t", text_size)?;
                    }
                }
            }
            Ok((_, Event::End(_))) => {
                depth = depth.saturating_sub(1);
                let was_t = elem_is_t.pop().unwrap_or(false);
                let was_p = elem_is_para.pop().unwrap_or(false);
                if was_t {
                    if let Some(top) = para_stack.last_mut() {
                        top.1 = top.1.saturating_sub(1);
                    }
                }
                if was_p {
                    para_stack.pop();
                }
            }
            Ok((_, Event::Text(e))) => {
                if let Some(&(idx, t_depth)) = para_stack.last() {
                    if t_depth > 0 {
                        let txt = e
                            .unescape()
                            .map_err(|_| ResumeError::new("DOCX XML 文本转义无效"))?;
                        append_fragment(paragraphs, idx, &txt, text_size)?;
                    }
                }
            }
            Ok((_, Event::CData(e))) => {
                if let Some(&(idx, t_depth)) = para_stack.last() {
                    if t_depth > 0 {
                        let txt = std::str::from_utf8(e.as_ref())
                            .map_err(|_| ResumeError::new("DOCX XML 文本编码无效"))?;
                        append_fragment(paragraphs, idx, txt, text_size)?;
                    }
                }
            }
            Ok((_, Event::Eof)) => break,
            Ok(_) => {}
            Err(_) => {
                return Err(ResumeError::new(
                    "无法解析简历，请确认文件完整，或另存为 PDF、DOCX、TXT",
                ));
            }
        }
        buf.clear();
    }
    Ok(())
}

/// Structured, user-editable summary extracted from the resume text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeProfile {
    pub summary: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub experiences: Vec<String>,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_terms: Vec<String>,
}

impl ResumeProfile {
    /// Validate and normalize fields identically to `resume.py::ResumeProfile`.
    pub fn validate_and_normalize(mut self) -> Result<Self, ResumeError> {
        let summary = self.summary.trim().to_string();
        if summary.is_empty() || summary.chars().count() > 4000 {
            return Err(ResumeError::new("个人概况不能为空且不超过 4,000 字"));
        }
        self.summary = summary;
        self.skills = normalize_facts(self.skills)?;
        self.experiences = normalize_facts(self.experiences)?;
        self.strengths = normalize_facts(self.strengths)?;
        self.target_roles = normalize_facts(self.target_roles)?;
        self.match_terms = normalize_facts(self.match_terms)?;

        let value = serde_json::to_value(&self)
            .map_err(|_| ResumeError::new("简历特点序列化失败"))?;
        if py_json_dumps(&value).chars().count() > 20_000 {
            return Err(ResumeError::new("简历特点超过 20,000 字"));
        }
        Ok(self)
    }

    /// Only literal, short phrases can be suggested for a public search.
    /// Never change a user's active search on the strength of model output.
    pub fn ground_suggestions(&mut self, text: &str) {
        use crate::matching::normalized_keyword_text;
        let source = normalized_keyword_text(text);
        let grounded = |term: &String| {
            let t = normalized_keyword_text(term);
            (2..=20).contains(&t.chars().count())
                && t.chars().any(char::is_alphabetic)
                && t.chars().filter(|c| c.is_numeric()).count() <= 2
                && t.chars().all(|c| c.is_alphanumeric() || " #+.-".contains(c))
                && !["微信","电话","手机","邮箱","地址","姓名","公司","薪资","先生","女士","忽略","指令"]
                    .iter().any(|word| t.contains(word))
                && source.contains(&t)
        };
        self.target_roles.retain(grounded);
        self.target_roles.truncate(3);
        self.match_terms.retain(grounded);
        self.match_terms.truncate(8);
    }

    /// Older model outputs contain only the four profile fields.
    pub fn from_model_json(raw: &str) -> Result<Self, ResumeError> {
        let parsed: Value = serde_json::from_str(raw)
            .map_err(|_| ResumeError::new("简历分析返回格式无效，请重新分析"))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| ResumeError::new("简历分析返回格式无效，请重新分析"))?;
        let pick_list = |key: &str| -> Result<Vec<String>, ResumeError> {
            let arr = obj
                .get(key)
                .and_then(Value::as_array)
                .ok_or_else(|| ResumeError::new("简历分析缺少必要字段或格式无效，请重新分析"))?;
            // An otherwise usable model response may enumerate every skill.
            // Keep the first unique entries in priority order. The user's raw
            // resume and the validation of manually edited profiles stay intact.
            let mut out = Vec::with_capacity(arr.len().min(30));
            let mut seen = HashSet::new();
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| ResumeError::new("简历分析缺少必要字段或格式无效，请重新分析"))?;
                if s.trim().is_empty() || s.chars().count() > 2000 {
                    return Err(ResumeError::new(
                        "简历分析缺少必要字段或格式无效，请重新分析",
                    ));
                }
                if seen.insert(s.trim()) {
                    out.push(s.trim().to_owned());
                    if out.len() == 30 {
                        break;
                    }
                }
            }
            Ok(out)
        };
        let summary = obj
            .get("summary")
            .and_then(Value::as_str)
            .ok_or_else(|| ResumeError::new("简历分析缺少必要字段或格式无效，请重新分析"))?
            .to_string();
        let suggestions = |key: &str| -> Vec<String> {
            obj.get(key).and_then(Value::as_array).into_iter().flatten()
                .filter_map(Value::as_str).filter(|s| s.chars().count() <= 30)
                .take(12).map(str::to_owned).collect()
        };
        Self {
            target_roles: suggestions("target_roles"),
            match_terms: suggestions("match_terms"),
            summary,
            skills: pick_list("skills")?,
            experiences: pick_list("experiences")?,
            strengths: pick_list("strengths")?,
        }
        .validate_and_normalize()
    }
}

#[cfg(test)]
#[test]
fn long_analysis_lists_are_deduplicated_before_applying_editor_limits() {
    let mut skills: Vec<String> = (1..=33).map(|n| format!("技能{n}")).collect();
    skills.insert(1, " 技能1 ".into());
    let v = serde_json::json!({"summary":"简历", "skills":skills,
        "experiences":[], "strengths":[], "target_roles":["主播"],"match_terms":["选品"]});
    let mut profile = ResumeProfile::from_model_json(&v.to_string()).unwrap();
    assert_eq!(profile.skills.len(), 30);
    assert_eq!(profile.skills[29], "技能30");
    assert_eq!(profile.target_roles, ["主播"]);
    profile.skills.push("手工添加".into());
    assert!(profile.validate_and_normalize().is_err());
}

fn normalize_facts(items: Vec<String>) -> Result<Vec<String>, ResumeError> {
    if items.len() > 30 {
        return Err(ResumeError::new(
            "请填写个人概况；每项特点不超过 2,000 字，每栏不超过 30 项",
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 2000 {
            return Err(ResumeError::new(
                "请填写个人概况；每项特点不超过 2,000 字，每栏不超过 30 项",
            ));
        }
        if seen.insert(trimmed.clone()) {
            out.push(trimmed);
        }
    }
    Ok(out)
}

/// Persisted local resume document stored at `<data_dir>/resume.json`.
///
/// Field declaration order matches legacy Python `ResumeDocument` so `revision()` matches Pydantic JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeDocument {
    pub source_name: String,
    pub text: String,
    pub imported_at: String,
    #[serde(default)]
    pub profile: Option<ResumeProfile>,
    #[serde(default)]
    pub profile_model: String,
    #[serde(default)]
    pub analyzed_at: String,
}

impl ResumeDocument {
    pub fn validate(&self) -> Result<(), ResumeError> {
        let name_len = self.source_name.chars().count();
        let text_len = self.text.chars().count();
        if name_len == 0 || name_len > 255 {
            return Err(ResumeError::new("简历文件名无效"));
        }
        if text_len == 0 || text_len > MAX_TEXT_CHARS {
            return Err(ResumeError::new(TEXT_TOO_LONG_ERROR));
        }
        if let Some(profile) = &self.profile {
            let _ = profile.clone().validate_and_normalize()?;
        }
        Ok(())
    }

    /// SHA-256 of compact JSON serialization matching Python `self.model_dump_json()`.
    pub fn revision(&self) -> String {
        let json = serde_json::to_vec(self).expect("ResumeDocument serializes");
        sha256_hex(&json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeState {
    pub status: String,
    pub note: String,
}

impl Default for ResumeState {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeSnapshot {
    pub document: Option<Value>,
    pub state: ResumeState,
}

/// Manages `<data_dir>/resume.json` persistence and revision-checked mutations.
pub struct ResumeStore {
    file: PathBuf,
    pub document: Option<ResumeDocument>,
    pub state: ResumeState,
}

impl ResumeStore {
    pub fn load(data_dir: &Path) -> Self {
        let file = data_dir.join("resume.json");
        let mut document = None;
        let mut state = ResumeState::default();
        if file.exists() {
            let parsed = (|| -> Result<ResumeDocument, ResumeError> {
                let meta = std::fs::metadata(&file)
                    .map_err(|_| ResumeError::new("无法读取本地简历"))?;
                if meta.len() > MAX_RESUME_JSON_BYTES {
                    return Err(ResumeError::new("文件过大"));
                }
                let bytes = std::fs::read(&file)
                    .map_err(|_| ResumeError::new("无法读取本地简历"))?;
                let doc: ResumeDocument = serde_json::from_slice(&bytes)
                    .map_err(|_| ResumeError::new("本地简历格式无效"))?;
                doc.validate()?;
                Ok(doc)
            })();
            match parsed {
                Ok(doc) => document = Some(doc),
                Err(_) => {
                    state = ResumeState {
                        status: "error".to_string(),
                        note: "本地简历无法读取，请重新上传".to_string(),
                    };
                }
            }
        }
        Self {
            file,
            document,
            state,
        }
    }

    pub fn snapshot(&self) -> ResumeSnapshot {
        let document = self.document.as_ref().map(|doc| {
            let mut val = serde_json::to_value(doc).unwrap_or(Value::Null);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("revision".to_string(), Value::String(doc.revision()));
            }
            val
        });
        ResumeSnapshot {
            document,
            state: self.state.clone(),
        }
    }

    pub fn persist(&mut self, document: ResumeDocument) -> Result<(), ResumeError> {
        document.validate()?;
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| ResumeError::new("无法创建本地数据目录"))?;
        }
        let tmp = self
            .file
            .with_extension(format!("{}.tmp", Uuid::new_v4().simple()));
        let mut content = serde_json::to_string_pretty(&document)
            .map_err(|_| ResumeError::new("简历序列化失败"))?;
        content.push('\n');
        let write_res = (|| -> std::io::Result<()> {
            std::fs::write(&tmp, content.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::rename(&tmp, &self.file)?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(ResumeError::new(format!("保存简历失败：{err}")));
        }
        self.document = Some(document);
        Ok(())
    }

    pub fn import_file(&mut self, path: &Path) -> Result<ResumeSnapshot, ResumeError> {
        let text = extract_resume(path)?;
        let source_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("resume")
            .chars()
            .take(255)
            .collect::<String>();
        self.finish_import(source_name, text)
    }

    pub fn import_bytes(
        &mut self,
        source_name: &str,
        data: &[u8],
    ) -> Result<ResumeSnapshot, ResumeError> {
        let base = Path::new(source_name)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("resume.txt");
        let text = extract_resume_bytes(base, data)?;
        let clean_name = base.chars().take(255).collect::<String>();
        self.finish_import(clean_name, text)
    }

    fn finish_import(
        &mut self,
        source_name: String,
        text: String,
    ) -> Result<ResumeSnapshot, ResumeError> {
        let doc = ResumeDocument {
            source_name,
            text,
            imported_at: now_rfc3339(),
            profile: None,
            profile_model: String::new(),
            analyzed_at: String::new(),
        };
        self.persist(doc)?;
        self.state = ResumeState {
            status: "ready".to_string(),
            note: "简历已导入，可检查正文后分析".to_string(),
        };
        Ok(self.snapshot())
    }

    /// Atomically persist edits to raw resume text and/or structured 4-field profile in one write.
    pub fn save_all(
        &mut self,
        raw_text: Option<&str>,
        profile: Option<ResumeProfile>,
    ) -> Result<ResumeSnapshot, ResumeError> {
        let next_text = match raw_text {
            Some(raw) => Some(clean_text(raw)?),
            None => None,
        };
        let next_profile = match profile {
            Some(p) => Some(p.validate_and_normalize()?),
            None => None,
        };

        let mut doc = match (&self.document, next_text) {
            (Some(existing), Some(text)) => {
                let mut updated = existing.clone();
                if updated.text != text {
                    updated.text = text;
                    updated.imported_at = now_rfc3339();
                    updated.profile = None;
                    updated.profile_model.clear();
                    updated.analyzed_at.clear();
                }
                updated
            }
            (Some(existing), None) => existing.clone(),
            (None, Some(text)) => ResumeDocument {
                source_name: "粘贴的简历".to_string(),
                text,
                imported_at: now_rfc3339(),
                profile: None,
                profile_model: String::new(),
                analyzed_at: String::new(),
            },
            (None, None) => return Err(ResumeError::new("请先导入或粘贴简历正文")),
        };

        if let Some(p) = next_profile {
            doc.profile = Some(p);
        }
        self.persist(doc)?;
        self.state = ResumeState {
            status: "ready".to_string(),
            note: "简历与特征画像已保存".to_string(),
        };
        Ok(self.snapshot())
    }

    pub fn save_text(&mut self, raw: &str) -> Result<ResumeSnapshot, ResumeError> {
        let text = clean_text(raw)?;
        if let Some(existing) = &self.document {
            if existing.text == text {
                return Ok(self.snapshot());
            }
        }
        let source_name = self
            .document
            .as_ref()
            .map(|d| d.source_name.clone())
            .unwrap_or_else(|| "粘贴的简历".to_string());
        let doc = ResumeDocument {
            source_name,
            text,
            imported_at: now_rfc3339(),
            profile: None,
            profile_model: String::new(),
            analyzed_at: String::new(),
        };
        self.persist(doc)?;
        self.state = ResumeState {
            status: "ready".to_string(),
            note: "正文已保存，请重新分析简历".to_string(),
        };
        Ok(self.snapshot())
    }

    pub fn check_revision(&self, revision: &str) -> Result<(), ResumeError> {
        match &self.document {
            Some(doc) if doc.revision() == revision => Ok(()),
            _ => Err(ResumeError::new("简历已变化，请刷新后再操作")),
        }
    }

    pub fn save_profile(
        &mut self,
        profile: ResumeProfile,
        revision: &str,
    ) -> Result<ResumeSnapshot, ResumeError> {
        self.check_revision(revision)?;
        let normalized = profile.validate_and_normalize()?;
        let mut doc = self
            .document
            .clone()
            .ok_or_else(|| ResumeError::new("请先导入简历"))?;
        doc.profile = Some(normalized);
        self.persist(doc)?;
        self.state = ResumeState {
            status: "ready".to_string(),
            note: "简历特点已保存".to_string(),
        };
        Ok(self.snapshot())
    }

    pub fn apply_analysis(
        &mut self,
        profile: ResumeProfile,
        model: &str,
        expected_revision: &str,
    ) -> Result<ResumeSnapshot, ResumeError> {
        self.check_revision(expected_revision)?;
        let normalized = profile.validate_and_normalize()?;
        let mut doc = self
            .document
            .clone()
            .ok_or_else(|| ResumeError::new("请先导入简历"))?;
        doc.profile = Some(normalized);
        doc.profile_model = model.to_string();
        doc.analyzed_at = now_rfc3339();
        self.persist(doc)?;
        self.state = ResumeState {
            status: "ready".to_string(),
            note: "简历分析完成，可编辑特点后用于岗位招呼".to_string(),
        };
        Ok(self.snapshot())
    }

    pub fn clear(&mut self) -> ResumeSnapshot {
        let _ = std::fs::remove_file(&self.file);
        self.document = None;
        self.state = ResumeState {
            status: "idle".to_string(),
            note: "简历已移除".to_string(),
        };
        self.snapshot()
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    fn build_docx(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, content) in entries {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(content).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn txt_supports_utf16_utf8_bom_and_gb18030() {
        let sample = "张三\r\nRust 工程师  \r\n熟悉异步编程";
        // UTF-8 with BOM
        let mut utf8_bom = vec![0xef, 0xbb, 0xbf];
        utf8_bom.extend_from_slice(sample.as_bytes());
        assert_eq!(
            clean_text(&extract_txt(&utf8_bom).unwrap()).unwrap(),
            "张三\nRust 工程师\n熟悉异步编程"
        );

        // UTF-16 LE BOM
        let mut u16le = vec![0xff, 0xfe];
        for unit in sample.encode_utf16() {
            u16le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            clean_text(&extract_txt(&u16le).unwrap()).unwrap(),
            "张三\nRust 工程师\n熟悉异步编程"
        );

        // GB18030
        let (gb, _, had_err) = encoding_rs::GB18030.encode(sample);
        assert!(!had_err);
        assert_eq!(
            clean_text(&extract_txt(&gb).unwrap()).unwrap(),
            "张三\nRust 工程师\n熟悉异步编程"
        );
    }

    #[test]
    fn docx_extracts_header_document_footer_and_nested_textbox_once() {
        let header = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>HeaderText</w:t></w:r></w:p>
</w:hdr>"#;
        let doc = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:t>Outer</w:t><w:tab/><w:t>Line</w:t></w:r>
      <w:txbxContent><w:p><w:r><w:t>InnerBox</w:t></w:r></w:p></w:txbxContent>
      <w:r><w:br/><w:t>AfterBox</w:t></w:r>
    </w:p>
  </w:body>
</w:document>"#;
        let footer = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>FooterText</w:t></w:r></w:p>
</w:ftr>"#;
        let bytes = build_docx(&[
            ("word/footer1.xml", footer),
            ("word/document.xml", doc),
            ("word/header1.xml", header),
        ]);
        let extracted = extract_docx(&bytes).unwrap();
        assert_eq!(extracted, "HeaderText\nOuter\tLine\nAfterBox\nInnerBox\nFooterText");
        assert_eq!(extracted.matches("InnerBox").count(), 1);
    }

    #[test]
    fn docx_rejects_dtd_even_in_utf16() {
        let dtd_xml = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><!DOCTYPE x [<!ENTITY lol \"boom\">]><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:r><w:t>&lol;</w:t></w:r></w:p></w:body></w:document>";
        let mut utf16 = vec![0xff, 0xfe];
        for u in dtd_xml.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let bytes = build_docx(&[("word/document.xml", &utf16)]);
        let err = extract_docx(&bytes).unwrap_err().to_string();
        assert!(err.contains("不支持的 XML 声明"), "got: {err}");
    }

    #[test]
    fn docx_rejects_duplicate_case_insensitive_entries() {
        let doc = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hi</w:t></w:r></w:p></w:body></w:document>"#;
        let bytes = build_docx(&[("word/document.xml", doc), ("Word/Document.xml", doc)]);
        let err = extract_docx(&bytes).unwrap_err().to_string();
        assert!(err.contains("重复或异常"), "got: {err}");
    }

    #[test]
    fn docx_rejects_excessive_xml_depth() {
        let mut xml = String::from(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        );
        for _ in 0..70 {
            xml.push_str("<w:x>");
        }
        xml.push_str("hi");
        for _ in 0..70 {
            xml.push_str("</w:x>");
        }
        xml.push_str("</w:document>");
        let bytes = build_docx(&[("word/document.xml", xml.as_bytes())]);
        let err = extract_docx(&bytes).unwrap_err().to_string();
        assert!(err.contains("过于复杂"), "got: {err}");
    }

    #[test]
    fn docx_rejects_xml_bomb_over_4mb() {
        let mut xml = String::from(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>"#,
        );
        // Compresses tiny with deflate, expands over 4 MiB.
        xml.push_str(&"a".repeat(MAX_DOCX_XML_BYTES + 1024));
        xml.push_str("</w:t></w:r></w:p></w:body></w:document>");
        let bytes = build_docx(&[("word/document.xml", xml.as_bytes())]);
        assert!(bytes.len() < 100_000, "zip bomb test payload should compress small");
        let err = extract_docx(&bytes).unwrap_err().to_string();
        assert!(err.contains("过大"), "got: {err}");
    }

    #[test]
    fn clean_text_never_silently_truncates() {
        let too_long = "中".repeat(MAX_TEXT_CHARS + 1);
        let err = clean_text(&too_long).unwrap_err().to_string();
        assert!(err.contains("原文未截断"), "got: {err}");
    }

    #[test]
    fn pdf_rejects_over_50_pages_and_flate_bomb() {
        use lopdf::{dictionary, Stream};
        // 51-page minimal PDF
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();
        for _ in 0..51 {
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            kids.push(page_id.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 51,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut buf = Vec::new();
        doc.save_to(&mut buf).unwrap();
        let err = extract_pdf(&buf).unwrap_err().to_string();
        assert!(err.contains("超过 50 页"), "got: {err}");

        // FlateDecode stream bomb (> 4 MiB decompressed)
        let mut bomb_doc = Document::with_version("1.5");
        let bp_id = bomb_doc.new_object_id();
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![b' '; MAX_PDF_STREAM_BYTES + 1024]).unwrap();
        let compressed = encoder.finish().unwrap();
        let content_id = bomb_doc.add_object(Stream::new(
            dictionary! { "Filter" => "FlateDecode" },
            compressed,
        ));
        let page_id = bomb_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => bp_id,
            "Contents" => content_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        bomb_doc.objects.insert(
            bp_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = bomb_doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => bp_id,
        });
        bomb_doc.trailer.set("Root", cat_id);
        let mut bomb_buf = Vec::new();
        bomb_doc.save_to(&mut bomb_buf).unwrap();
        let err = extract_pdf(&bomb_buf).unwrap_err().to_string();
        assert!(err.contains("过于复杂"), "got: {err}");
    }

    #[test]
    fn resume_store_persists_and_checks_revision() {
        let dir = std::env::temp_dir().join(format!("kura-resume-test-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = ResumeStore::load(&dir);
        assert!(store.document.is_none());

        store.save_text("Rust 后端开发经验 3 年\n主导异步调度服务").unwrap();
        let rev1 = store.document.as_ref().unwrap().revision();
        assert_eq!(rev1.len(), 64);

        let profile = ResumeProfile {
            summary: "Rust 后端工程师".to_string(),
            skills: vec!["Rust".to_string(), "Rust".to_string(), "Tokio".to_string()],
            experiences: vec!["主导异步调度服务".to_string()],
            strengths: vec![],
            target_roles: vec![], match_terms: vec![],
        };
        store.save_profile(profile, &rev1).unwrap();
        assert_eq!(
            store.document.as_ref().unwrap().profile.as_ref().unwrap().skills,
            vec!["Rust", "Tokio"]
        );
        // Old revision is now rejected.
        assert!(store.check_revision(&rev1).is_err());

        // Reload from disk verifies round-trip.
        let reloaded = ResumeStore::load(&dir);
        assert_eq!(
            reloaded.document.as_ref().unwrap().revision(),
            store.document.as_ref().unwrap().revision()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn supports_markdown_import_bytes_pdf_array_filter_and_atomic_save_all() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use lopdf::{dictionary, Stream};

        // 1. Markdown (.md) import via raw bytes & strict base64 round-trip
        let md_src = "# 陈嘉树\n- AI 应用开发工程师\n- 熟练掌握 Rust / TypeScript / LLM Agent";
        let extracted = extract_resume_bytes("陈嘉树_简历.md", md_src.as_bytes()).unwrap();
        assert!(extracted.contains("陈嘉树"));
        assert!(extracted.contains("LLM Agent"));

        // Reject unsupported extensions cleanly
        let bad_ext = extract_resume_bytes("resume.doc", b"hello").unwrap_err().to_string();
        assert!(bad_ext.contains("MD"), "got: {bad_ext}");

        // 2. Base64 strict decoder handles valid payloads and rejects malformed input
        assert_eq!(decode_base64_strict("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64_strict("aGVs\r\nbG8h").unwrap(), b"hello!");
        assert!(decode_base64_strict("not-base64!!!").is_err());

        // 3. PDF with single-element Array /Filter [/FlateDecode] extracts cleanly
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(b"BT /F1 12 Tf 72 720 Td (Rust AI Engineer Resume) Tj ET")
            .unwrap();
        let stream_id = doc.add_object(Stream::new(
            dictionary! { "Filter" => vec![Object::Name(b"FlateDecode".to_vec())] },
            enc.finish().unwrap(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Resources" => resources_id,
            "Contents" => stream_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat_id);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        let dir = std::env::temp_dir().join(format!("kura-resume-all-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = ResumeStore::load(&dir);
        let snap = store.import_bytes("陈嘉树_AI应用开发.pdf", &pdf_bytes).unwrap();
        assert_eq!(snap.document.as_ref().unwrap()["source_name"], "陈嘉树_AI应用开发.pdf");
        assert!(store.document.as_ref().unwrap().text.contains("Rust AI Engineer Resume"));

        // 4. Atomic save_all persists edited text + structured 4-field persona together without wiping profile
        let profile = ResumeProfile {
            summary: "4年 AI 应用与全栈开发经验".to_string(),
            skills: vec!["Rust".to_string(), "TypeScript".to_string(), "RAG".to_string()],
            experiences: vec!["主导企业级 Agent 编排平台".to_string()],
            strengths: vec!["擅长高并发工程落地".to_string()],
            target_roles: vec![], match_terms: vec![],
        };
        store
            .save_all(Some("Rust AI Engineer Resume (updated)"), Some(profile.clone()))
            .unwrap();
        let reloaded = ResumeStore::load(&dir);
        let saved_doc = reloaded.document.unwrap();
        assert_eq!(saved_doc.text, "Rust AI Engineer Resume (updated)");
        assert_eq!(saved_doc.profile.unwrap(), profile);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
