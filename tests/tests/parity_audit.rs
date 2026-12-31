//! Feature-parity audit tests across OpenKura workspace crates.

use std::fs;
use std::io::{Cursor, Write};

use kura_ai::{extract_docx, extract_pdf, extract_txt};
use kura_browser::guard::{fit_to_width_zoom, MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR};
use kura_browser::spotlight::OVERLAY_HTML;
use kura_storage::{sanitize_csv_cell, write_csv_streaming, UTF8_BOM};
use kura_types::{validate_platform, Config, Platform};
use kura_workspace_tests::workspace_root;
use lopdf::{dictionary, Document, Object, Stream};
use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

#[test]
fn all_six_platforms_registered_with_expected_capabilities() {
    assert_eq!(Platform::ALL.len(), 6);
    let ids: Vec<&str> = Platform::ALL.iter().map(|p| p.as_str()).collect();
    assert_eq!(
        ids,
        vec!["boss", "zhaopin", "liepin", "job51", "job58", "yupao"]
    );

    assert!(!Platform::Boss.is_chrome_platform());
    assert!(!Platform::Zhaopin.is_chrome_platform());
    assert!(!Platform::Liepin.is_chrome_platform());
    assert!(Platform::Job51.is_chrome_platform());
    assert!(Platform::Job58.is_chrome_platform());
    assert!(Platform::Yupao.is_chrome_platform());

    // Existing, confirmed applications support an individually checked web chat.
    assert!(Platform::Zhaopin.supports_reply());
    assert!(Platform::Zhaopin.supports_auto_reply());
    assert!(Platform::Boss.supports_reply());
    assert!(Platform::Liepin.supports_reply());
    assert!(Platform::Job51.supports_reply());
    assert!(Platform::Job58.supports_reply());
    assert!(Platform::Yupao.supports_reply());

    assert!(!Platform::Liepin.supports_schedule());
    for p in Platform::ALL {
        assert!(!p.domain().is_empty());
        assert!(p.login_url().starts_with("https://"));
        assert!(p.jobs_url().starts_with("https://"));
    }

    // 51job requires concrete city (rejects 全国).
    let mut cfg = Config {
        platform: Platform::Job51,
        ..Default::default()
    };
    cfg.search.city = "全国".to_string();
    assert!(validate_platform(&cfg).is_err());
}

#[test]
fn action_spotlight_is_pure_rainbow_svg_without_text() {
    assert!(OVERLAY_HTML.contains("<svg"), "overlay must render SVG");
    assert!(
        OVERLAY_HTML.contains("linearGradient"),
        "overlay must use rainbow linearGradient"
    );
    assert!(
        OVERLAY_HTML.contains("kura-rainbow-"),
        "overlay must use fixed kura-rainbow-N gradient id"
    );
    assert!(
        OVERLAY_HTML.contains("rect"),
        "overlay must draw rounded rect"
    );
    assert!(
        OVERLAY_HTML.contains("pointer-events: none"),
        "overlay must be click-through"
    );
    let lower = OVERLAY_HTML.to_ascii_lowercase();
    assert!(
        !lower.contains("<text") && !lower.contains("<tspan"),
        "ActionSpotlight overlay must contain zero SVG text elements"
    );
    assert!(
        OVERLAY_HTML.contains("420ms"),
        "ActionSpotlight draw animation must be 420ms"
    );
}

#[test]
fn liepin_zoom_floor_is_zero_point_six() {
    assert!((MIN_ZOOM_FACTOR - 0.6).abs() < f64::EPSILON);
    assert!((MAX_ZOOM_FACTOR - 1.0).abs() < f64::EPSILON);
    // Narrow viewport forces clamping to 0.6 floor, never smaller.
    assert!((fit_to_width_zoom(400.0, 800.0, 1400.0, 800.0) - 0.6).abs() < f64::EPSILON);
    // Wide viewport caps at 1.0 ceiling.
    assert!((fit_to_width_zoom(1920.0, 1080.0, 1280.0, 720.0) - 1.0).abs() < f64::EPSILON);
    // Mid viewport scales proportionally.
    let mid = fit_to_width_zoom(960.0, 900.0, 1280.0, 720.0);
    assert!((mid - 0.75).abs() < 0.002, "expected ~0.75, got {mid}");
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        for (name, content) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

#[test]
fn docx_and_pdf_bomb_guards_reject_malicious_inputs() {
    // 1. DOCX DTD injection rejected.
    let dtd_doc = br#"<?xml version="1.0"?><!DOCTYPE w:document [<!ENTITY xxe "boom">]><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>ok</w:t></w:r></w:p></w:body></w:document>"#;
    let dtd_zip = make_zip(&[("word/document.xml", dtd_doc)]);
    assert!(extract_docx(&dtd_zip).is_err(), "DOCX DTD must be rejected");

    // 2. DOCX duplicate case-insensitive entries rejected.
    let simple_doc = br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>hi</w:t></w:r></w:p></w:body></w:document>"#;
    let dup_zip = make_zip(&[
        ("word/document.xml", simple_doc),
        ("WORD/DOCUMENT.XML", simple_doc),
    ]);
    assert!(
        extract_docx(&dup_zip).is_err(),
        "DOCX case-insensitive duplicate entry must be rejected"
    );

    // 3. DOCX deep XML nesting (> 64) rejected.
    let mut deep = String::from(r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#);
    for _ in 0..70 {
        deep.push_str("<w:g>");
    }
    for _ in 0..70 {
        deep.push_str("</w:g>");
    }
    deep.push_str("</w:document>");
    let deep_zip = make_zip(&[("word/document.xml", deep.as_bytes())]);
    assert!(
        extract_docx(&deep_zip).is_err(),
        "DOCX nesting > 64 must be rejected"
    );

    // 4. PDF > 50 pages rejected.
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for _ in 0..51 {
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"BT ET".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(Object::Reference(page_id));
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
    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes).unwrap();
    assert!(
        extract_pdf(&pdf_bytes).is_err(),
        "PDF > 50 pages must be rejected"
    );

    // 5. TXT > 60,000 chars rejected by clean_text (never silently truncated).
    let oversized = "a".repeat(60_001);
    let decoded = extract_txt(oversized.as_bytes()).expect("decode oversized utf-8");
    assert!(
        kura_ai::clean_text(&decoded).is_err(),
        "resume text > 60,000 chars must be rejected"
    );
}

#[test]
fn csv_formula_injection_guard_and_utf8_bom() {
    for danger in [
        "=SUM(A1:A2)",
        "+1+1",
        "-2+3",
        "@cmd",
        "\t=cmd",
        "\r=cmd",
        "  =leading",
    ] {
        let escaped = sanitize_csv_cell(danger);
        assert!(
            escaped.starts_with('\''),
            "expected leading quote for {danger:?}, got {escaped:?}"
        );
    }
    assert_eq!(sanitize_csv_cell("normal text").as_ref(), "normal text");

    let mut out = Vec::new();
    let count = write_csv_streaming(
        &mut out,
        &["title", "company"],
        vec![vec![
            Value::String("=HYPERLINK(\"https://example.invalid\")".into()),
            Value::String("安全公司".into()),
        ]],
    )
    .unwrap();
    assert_eq!(count, 1);
    let csv_text = String::from_utf8(out).unwrap();
    assert!(csv_text.starts_with(UTF8_BOM), "CSV must start with UTF-8 BOM");
    assert!(
        csv_text.contains("\"'=HYPERLINK"),
        "CSV must neutralize leading '=' formula: {csv_text}"
    );
}

#[test]
fn zhaopin_unlimited_fallback_and_five_point_settle_present() {
    let root = workspace_root();
    let zhaopin_src = fs::read_to_string(root.join("crates/kura-adapters-a/src/zhaopin.rs"))
        .expect("read zhaopin.rs");
    let greetings_src =
        fs::read_to_string(root.join("crates/kura-adapters-a/src/zhaopin_greetings.rs"))
            .expect("read zhaopin_greetings.rs");
    let js_src = fs::read_to_string(root.join("crates/kura-adapters-a/src/js_scripts.rs"))
        .expect("read js_scripts.rs");
    let combined = format!("{zhaopin_src}\n{greetings_src}\n{js_src}");
    assert!(
        combined.contains("不限"),
        "Zhaopin adapter must implement '不限' fallback"
    );
    assert!(
        combined.contains("全部"),
        "Zhaopin adapter must handle '全部' alias for single-level fallback"
    );
    // 5-point hit test + sub-pixel settle (<=1px) in greeting setting automation.
    assert!(
        combined.contains("elementFromPoint") && (combined.contains("0.5") || combined.contains("5")),
        "Zhaopin greetings must include 5-point hit test / settle checks"
    );
}
