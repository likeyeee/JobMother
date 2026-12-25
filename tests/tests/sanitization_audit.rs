//! Open-source sanitization audit across the entire `open-kura` tree.

use std::fs;
use std::path::{Path, PathBuf};

use kura_workspace_tests::workspace_root;
use regex::Regex;

fn should_skip_dir(name: &str) -> bool {
    matches!(name, "target" | ".git" | "node_modules" | "__pycache__")
}

fn is_text_extension(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "rs" | "toml"
            | "lock"
            | "md"
            | "txt"
            | "yaml"
            | "yml"
            | "json"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "html"
            | "css"
            | "svg"
            | "cmd"
            | "ps1"
            | "sh"
            | "example"
            | "gitignore"
    ) {
        return true;
    }
    matches!(
        path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        ".env.example" | ".gitignore" | "LICENSE-MIT" | "LICENSE-APACHE"
    )
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if !should_skip_dir(&name) {
                collect_files(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

#[test]
fn zero_proprietary_references_or_secrets() {
    let root = workspace_root();
    let mut files = Vec::new();
    collect_files(&root, &mut files);
    assert!(!files.is_empty(), "workspace must contain files");

    // Assemble forbidden literals via concat! so this audit file never self-matches.
    let forbidden_literals: Vec<(&str, String)> = vec![
        ("proprietary_domain", concat!("poorzz", ".top").to_string()),
        (
            "proprietary_release_tag",
            concat!("kura-release-", "20261030").to_string(),
        ),
        ("cloud_client", concat!("Cloud", "Client").to_string()),
        ("license_panel", concat!("License", "Panel").to_string()),
        ("win_machine_guid", concat!("Machine", "Guid").to_string()),
        (
            "mac_platform_uuid",
            concat!("IOPlatform", "UUID").to_string(),
        ),
        ("wechat_qr_file", concat!("wechat", "-qr").to_string()),
        ("wx_qr_file", concat!("wx", "-qr").to_string()),
        ("pay_qr_file", concat!("pay", "-qr").to_string()),
        ("community_qr_file", concat!("community", "-qr").to_string()),
        (
            "proprietary_public_jobs",
            concat!("publicJob", "Browser").to_string(),
        ),
    ];

    let secret_patterns: Vec<(&str, Regex)> = vec![
        (
            "openai_or_deepseek_sk_key",
            Regex::new(r"\bsk-[A-Za-z0-9]{20,}\b").unwrap(),
        ),
        (
            "google_api_key",
            Regex::new(r"\bAIza[0-9A-Za-z_\-]{35}\b").unwrap(),
        ),
        (
            "aws_access_key",
            Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
        ),
    ];

    let mut violations = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        // Check filenames for private QR images or leftovers.
        let lower_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if (lower_name.contains("qr") || lower_name.contains("wechat") || lower_name.contains("wxpay"))
            && (lower_name.ends_with(".png")
                || lower_name.ends_with(".jpg")
                || lower_name.ends_with(".jpeg")
                || lower_name.ends_with(".webp")
                || lower_name.ends_with(".svg"))
        {
            violations.push(format!("{rel}: suspicious QR/WeChat image asset"));
        }

        if !is_text_extension(path) {
            continue;
        }
        // Skip lockfile from generic secret regexes? Still scan forbidden literals.
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let lower_content = content.to_ascii_lowercase();
        for (label, needle) in &forbidden_literals {
            let needle_lower = needle.to_ascii_lowercase();
            if let Some(pos) = lower_content.find(&needle_lower) {
                let line = content[..pos].bytes().filter(|&b| b == b'\n').count() + 1;
                violations.push(format!("{rel}:{line}: forbidden token ({label})"));
            }
        }
        if rel != "Cargo.lock" {
            for (label, re) in &secret_patterns {
                if let Some(m) = re.find(&content) {
                    let line = content[..m.start()].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!("{rel}:{line}: potential secret ({label})"));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Sanitization audit failed ({} hits):\n{}",
        violations.len(),
        violations.join("\n")
    );
}

#[test]
fn dual_license_and_example_templates_exist() {
    let root = workspace_root();
    for file in [
        "LICENSE-MIT",
        "LICENSE-APACHE",
        ".env.example",
        "config.example.yaml",
        ".gitignore",
        "README.md",
    ] {
        let path = root.join(file);
        assert!(path.is_file(), "missing required root file: {file}");
        let text = fs::read_to_string(&path).expect("read root file");
        assert!(!text.trim().is_empty(), "required root file is empty: {file}");
    }
    let mit = fs::read_to_string(root.join("LICENSE-MIT")).unwrap();
    assert!(mit.contains("MIT License"), "LICENSE-MIT missing header");
    let apache = fs::read_to_string(root.join("LICENSE-APACHE")).unwrap();
    assert!(
        apache.contains("Apache License"),
        "LICENSE-APACHE missing header"
    );
    let env_example = fs::read_to_string(root.join(".env.example")).unwrap();
    assert!(
        env_example.contains("KURA_LLM_API_KEY="),
        ".env.example missing KURA_LLM_API_KEY"
    );
    assert!(
        !env_example.contains("sk-"),
        ".env.example must not contain a real API key"
    );
}

#[test]
fn release_profile_is_size_optimized() {
    let root = workspace_root();
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    for required in [
        "[profile.release]",
        "opt-level = \"z\"",
        "lto = true",
        "codegen-units = 1",
        "panic = \"abort\"",
        "strip = true",
    ] {
        assert!(
            cargo_toml.contains(required),
            "root Cargo.toml missing release optimization: {required}"
        );
    }
}

#[test]
fn splash_screen_is_strict_csp_and_offline() {
    let root = workspace_root();
    let splash_html = fs::read_to_string(root.join("crates/kura-desktop/ui/splash.html"))
        .expect("read splash.html");
    let splash_js =
        fs::read_to_string(root.join("crates/kura-desktop/ui/splash.js")).expect("read splash.js");

    let script_tag = Regex::new(r"(?i)<script\b[^>]*>").unwrap();
    let src_attr = Regex::new(r"(?i)\bsrc\s*=").unwrap();
    let tags: Vec<&str> = script_tag.find_iter(&splash_html).map(|m| m.as_str()).collect();
    assert!(!tags.is_empty(), "splash.html must load external splash.js");
    for tag in tags {
        assert!(
            src_attr.is_match(tag),
            "splash.html must not contain inline <script> (strict script-src 'self' CSP): {tag}"
        );
    }
    assert!(
        splash_html.contains("splash.js"),
        "splash.html must load external splash.js"
    );
    let ext_url = Regex::new(r"https?://").unwrap();
    for (name, body) in [("splash.html", &splash_html), ("splash.js", &splash_js)] {
        for m in ext_url.find_iter(body) {
            let tail = &body[m.start()..];
            assert!(
                tail.starts_with("http://www.w3.org/2000/svg"),
                "{name} contains disallowed external URL: {}",
                &tail[..tail.len().min(60)]
            );
        }
    }
    assert!(
        splash_js.contains("close_splashscreen"),
        "splash.js must invoke close_splashscreen"
    );
}
