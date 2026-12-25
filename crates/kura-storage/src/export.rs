use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use rayon::prelude::*;
use serde_json::{Map, Value};
use thiserror::Error;

use crate::schema::set_private_file_permissions;

pub const UTF8_BOM: &str = "\u{FEFF}";
pub const DEFAULT_CSV_HEADERS: &[&str] = &["job_id", "title", "company", "status", "url"];
const FORMULA_TRIGGERS: &[char] = &['=', '+', '-', '@', '\t', '\r'];

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("导出文件已存在，请使用新文件名")]
    AlreadyExists,
    #[error("导出扩展名必须为 .csv 或 .json")]
    UnsupportedExtension,
    #[error("IO 错误：{0}")]
    Io(#[from] io::Error),
    #[error("CSV 写入失败：{0}")]
    Csv(#[from] csv::Error),
    #[error("JSON 序列化失败：{0}")]
    Json(#[from] serde_json::Error),
}

/// Filter criteria evaluated in parallel with Rayon over large record slices.
#[derive(Debug, Clone, Default)]
pub struct RowFilter {
    pub platform: Option<String>,
    pub status: Option<String>,
    pub query: Option<String>,
}

/// Zero-copy Excel/Calc formula injection guard matching `boss_cli.cli.export_rows`.
/// Prefixes values starting with `=`, `+`, `-`, `@`, `\t`, or `\r` (directly or after
/// leading whitespace) with a single quote `'`.
pub fn sanitize_csv_cell(value: &str) -> Cow<'_, str> {
    if value.starts_with(FORMULA_TRIGGERS) || value.trim_start().starts_with(FORMULA_TRIGGERS) {
        let mut escaped = String::with_capacity(value.len() + 1);
        escaped.push('\'');
        escaped.push_str(value);
        Cow::Owned(escaped)
    } else {
        Cow::Borrowed(value)
    }
}

/// Convert a JSON cell value to a CSV-safe borrowed/owned string without mutating numbers.
pub fn value_to_csv_cell(value: Option<&Value>) -> Cow<'_, str> {
    match value {
        None | Some(Value::Null) => Cow::Borrowed(""),
        Some(Value::String(s)) => sanitize_csv_cell(s),
        Some(Value::Bool(b)) => Cow::Borrowed(if *b { "true" } else { "false" }),
        Some(Value::Number(n)) => Cow::Owned(n.to_string()),
        Some(other) => {
            let encoded = serde_json::to_string(other).unwrap_or_default();
            match sanitize_csv_cell(&encoded) {
                Cow::Borrowed(_) => Cow::Owned(encoded),
                Cow::Owned(owned) => Cow::Owned(owned),
            }
        }
    }
}

/// Stream rows directly into `writer` as UTF-8 CSV with leading BOM (`\u{FEFF}`)
/// and Excel formula neutralization. Does not buffer the entire CSV in memory.
pub fn write_csv_streaming<W, I, S>(
    writer: W,
    headers: &[S],
    rows: I,
) -> Result<usize, ExportError>
where
    W: Write,
    S: AsRef<str>,
    I: IntoIterator<Item = Vec<Value>>,
{
    let mut buf = BufWriter::new(writer);
    buf.write_all(UTF8_BOM.as_bytes())?;
    let mut csv_writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(buf);
    csv_writer.write_record(headers.iter().map(AsRef::as_ref))?;
    let mut count = 0usize;
    for row in rows {
        let record: Vec<Cow<'_, str>> = headers
            .iter()
            .enumerate()
            .map(|(idx, _)| value_to_csv_cell(row.get(idx)))
            .collect();
        csv_writer.write_record(record.iter().map(Cow::as_ref))?;
        count += 1;
    }
    csv_writer.flush()?;
    let mut inner = csv_writer
        .into_inner()
        .map_err(|err| ExportError::Io(err.into_error()))?;
    inner.flush()?;
    Ok(count)
}

/// Stream JSON object maps (or references from Rayon filtering) directly to CSV
/// with UTF-8 BOM and formula neutralization.
pub fn write_csv_from_maps<W: Write, S: AsRef<str>>(
    writer: W,
    headers: &[S],
    rows: &[&Map<String, Value>],
) -> Result<usize, ExportError> {
    let mut buf = BufWriter::new(writer);
    buf.write_all(UTF8_BOM.as_bytes())?;
    let mut csv_writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(buf);
    csv_writer.write_record(headers.iter().map(AsRef::as_ref))?;
    let mut count = 0usize;
    for row in rows {
        let record: Vec<Cow<'_, str>> = headers
            .iter()
            .map(|key| value_to_csv_cell(row.get(key.as_ref())))
            .collect();
        csv_writer.write_record(record.iter().map(Cow::as_ref))?;
        count += 1;
    }
    csv_writer.flush()?;
    let mut inner = csv_writer
        .into_inner()
        .map_err(|err| ExportError::Io(err.into_error()))?;
    inner.flush()?;
    Ok(count)
}

/// Stream pretty-printed JSON directly to `writer` through a `BufWriter`.
pub fn write_json_streaming<W: Write, T: serde::Serialize + ?Sized>(
    writer: W,
    value: &T,
) -> Result<(), ExportError> {
    let mut buf = BufWriter::new(writer);
    serde_json::to_writer_pretty(&mut buf, value)?;
    buf.flush()?;
    Ok(())
}

/// Export object rows to a brand-new `.csv` or `.json` file (atomic create, never overwrites).
pub fn export_rows(path: &Path, rows: &[Map<String, Value>]) -> Result<usize, ExportError> {
    let headers: Vec<String> = rows
        .first()
        .map(|row| row.keys().cloned().collect())
        .unwrap_or_else(|| DEFAULT_CSV_HEADERS.iter().map(|s| (*s).to_string()).collect());
    let refs: Vec<&Map<String, Value>> = rows.iter().collect();
    export_rows_with_headers(path, &headers, &refs)
}

/// Export object map references with explicit column order to a brand-new `.csv` or `.json` file.
pub fn export_rows_with_headers<S: AsRef<str>>(
    path: &Path,
    headers: &[S],
    rows: &[&Map<String, Value>],
) -> Result<usize, ExportError> {
    if path.exists() {
        return Err(ExportError::AlreadyExists);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let is_csv = match ext.as_deref() {
        Some("csv") => true,
        Some("json") => false,
        _ => return Err(ExportError::UnsupportedExtension),
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Err(ExportError::AlreadyExists)
        }
        Err(err) => return Err(ExportError::Io(err)),
    };
    let _ = set_private_file_permissions(path);
    if is_csv {
        write_csv_from_maps(file, headers, rows)
    } else {
        write_json_streaming(file, rows)?;
        Ok(rows.len())
    }
}

/// Rayon-accelerated zero-copy parallel filtering over history/job JSON maps.
pub fn filter_rows_parallel<'a>(
    rows: &'a [Map<String, Value>],
    filter: &RowFilter,
) -> Vec<&'a Map<String, Value>> {
    let platform = filter
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status = filter
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_lower = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    rows.par_iter()
        .filter(|row| {
            if let Some(target_platform) = platform {
                let row_platform = row
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or("boss");
                if row_platform != target_platform {
                    return false;
                }
            }
            if let Some(target_status) = status {
                let row_status = row.get("status").and_then(Value::as_str).unwrap_or("");
                if row_status != target_status {
                    return false;
                }
            }
            if let Some(ref needle) = query_lower {
                const SEARCH_FIELDS: &[&str] = &[
                    "job_id",
                    "title",
                    "company",
                    "location",
                    "salary",
                    "message",
                    "note",
                    "url",
                ];
                let matched = SEARCH_FIELDS.iter().any(|field| {
                    row.get(*field)
                        .and_then(Value::as_str)
                        .is_some_and(|val| val.to_lowercase().contains(needle))
                });
                if !matched {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// Generic Rayon parallel filter helper returning zero-copy references.
pub fn filter_parallel<T, F>(items: &[T], predicate: F) -> Vec<&T>
where
    T: Sync,
    F: Fn(&T) -> bool + Sync + Send,
{
    items.par_iter().filter(|item| predicate(item)).collect()
}
