//! Vesey idea capture: write a dictated transcript as one Markdown file in
//! the Vesey library's `inbox/`, well formed from birth.
//!
//! The file format is Vesey's (see Vesey's `docs/design.md`, "Ideas and
//! Beamer"): a YAML header with a fresh ULID, `kind: idea`, the created
//! time and `status: active`, then the transcript as the body. Vesey flags
//! files without a header rather than adopting them, so an idea file is
//! never written half-formed: the bytes are built whole and landed with
//! the existing atomic write (temp file + rename).
//!
//! The library folder is fixed at `Documents/Vesey` — Vesey's own default
//! location — rather than read from Vesey's `config.toml`, so this module
//! has no config of its own. Vesey's own sync carries the file between
//! machines.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// `<Documents>/Vesey/inbox`, Vesey's default library location.
pub(crate) fn inbox_dir() -> PathBuf {
    let base = dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Vesey").join("inbox")
}

/// Dictate one idea into `inbox/`. Returns the file written.
pub(crate) fn write_idea(text: &str) -> Result<PathBuf> {
    let id = ulid::Ulid::new().to_string();
    let created = chrono::Local::now().to_rfc3339();
    write_idea_to(&inbox_dir(), text, &id, &created)
}

fn write_idea_to(dir: &Path, text: &str, id: &str, created: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let dest = dir.join(unique_name(dir, &file_stem(text)));
    let bytes = render_idea(text, id, created).into_bytes();
    crate::notes::sync_doc::write_atomic_bytes(&dest, "md", &bytes)?;
    Ok(dest)
}

/// The whole file: header lines in Vesey's order, then the transcript with
/// LF endings and exactly the trailing newline Vesey writes.
fn render_idea(text: &str, id: &str, created: &str) -> String {
    let mut body = normalize(text);
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    format!(
        "---\nid: {id}\nkind: idea\ncreated: {created}\nstatus: active\norigin: beamer\n---\n{body}"
    )
}

fn normalize(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_string()
    }
}

/// File stem from the transcript's first line, as Vesey names an idea it
/// creates itself: first line, truncated, then Windows-sanitized.
fn file_stem(text: &str) -> String {
    let first_line = normalize(text)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    let date_fallback =
        format!("Idea {}", chrono::Local::now().format("%Y-%m-%d"));
    let raw = if first_line.is_empty() { date_fallback.clone() } else { first_line };
    sanitize(&truncate(&raw, 60)).unwrap_or(date_fallback)
}

fn truncate(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim().to_string()
}

/// Vesey's `names::sanitize`, ported: a name that works on callisto must
/// also work on bearcave. Illegal characters are dropped, not replaced;
/// device names get an underscore.
fn sanitize(raw: &str) -> std::result::Result<String, ()> {
    const MAX_BYTES: usize = 120;
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let kept: String = raw
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !"<>:\\\"/\\\\|?*".contains(*c))
        .collect();
    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut name = collapsed.trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if name.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name = name.trim_end_matches(['.', ' ']).to_string();
    }
    if name.is_empty() {
        return Err(());
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) || name.eq_ignore_ascii_case("_group") {
        name.push('_');
    }
    Ok(name)
}

/// Vesey's `unique_name`, ported: `stem.md`, then `stem 2.md`, `stem 3.md`,
/// compared case-insensitively because Linux accepts `A.md` and `a.md`
/// together and bearcave doesn't.
fn unique_name(dir: &Path, stem: &str) -> String {
    let existing: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let mut candidate = stem.to_string();
    let mut n = 2;
    while existing.contains(&format!("{candidate}.md").to_lowercase()) {
        candidate = format!("{stem} {n}");
        n += 1;
    }
    format!("{candidate}.md")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("beamer-vesey-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn sanitize_drops_what_windows_forbids() {
        assert_eq!(sanitize("Why: a question?").unwrap(), "Why a question");
        assert_eq!(sanitize("a/b\\c|d*e").unwrap(), "abcde");
        assert_eq!(sanitize("  Draft ... ").unwrap(), "Draft");
        assert_eq!(sanitize("con").unwrap(), "con_");
        assert!(sanitize("???").is_err());
    }

    #[test]
    fn render_is_a_vesey_idea_file() {
        let out = render_idea(
            "A keeper who oils the lamp every night.",
            "01JC8ZQ4M2",
            "2026-12-24T12:00:00-08:00",
        );
        assert_eq!(
            out,
            "---\nid: 01JC8ZQ4M2\nkind: idea\ncreated: 2026-12-24T12:00:00-08:00\n\
             status: active\norigin: beamer\n---\nA keeper who oils the lamp every night.\n"
        );
    }

    #[test]
    fn render_normalizes_crlf() {
        let out = render_idea("one\r\ntwo\rthree", "01JC8ZQ4M2", "2026-12-24T12:00:00-08:00");
        assert!(out.ends_with("one\ntwo\nthree\n"), "{out:?}");
        assert!(!out.contains('\r'));
    }

    #[test]
    fn writes_named_from_the_first_line_and_uniquifies() {
        let dir = temp_dir("write");
        let first = write_idea_to(&dir, "The red door opens inward?", "01JC8ZQ4M2", "2026-12-24T12:00:00-08:00").unwrap();
        assert_eq!(first.file_name().unwrap(), "The red door opens inward.md");
        let second = write_idea_to(&dir, "The red door opens inward?", "01JC8ZQ4M3", "2026-12-24T12:01:00-08:00").unwrap();
        assert_eq!(second.file_name().unwrap(), "The red door opens inward 2.md");
        let body = std::fs::read_to_string(&first).unwrap();
        assert!(body.starts_with("---\nid: 01JC8ZQ4M2\nkind: idea\n"), "{body:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
