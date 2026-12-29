//! Cross-platform filename/path sanitization and HTTP Content-Range parsing (AGPL-3.0-only).

#[cfg(test)]
use crate::manager::{err, Result};
use unicode_normalization::UnicodeNormalization;

pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    let first = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&first.as_str()) {
        return true;
    }
    let Some(suffix) = first
        .strip_prefix("COM")
        .or_else(|| first.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = suffix.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('1'..='9' | '¹' | '²' | '³'), None)
    )
}

pub fn safe_name(input: &str) -> String {
    let mut name: String = input
        .nfc()
        .map(|c| {
            if c.is_control() || "\\/:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    name = name.trim().trim_end_matches(['.', ' ']).into();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        name = "未命名文件".into();
    }
    if is_windows_reserved_name(&name) {
        name = format!("_{name}");
    }
    if name.len() > 180 {
        let ext = std::path::Path::new(&name)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| trim_utf8(s, 19).trim_end_matches(['.', ' ']))
            .filter(|s| !s.is_empty())
            .map(|s| format!(".{s}"))
            .unwrap_or_default();
        let stem = if ext.is_empty() {
            name.as_str()
        } else {
            name.rsplit_once('.').map(|(s, _)| s).unwrap_or(&name)
        };
        let mut trimmed_stem = trim_utf8(stem, 180usize.saturating_sub(ext.len()))
            .trim_end_matches(['.', ' '])
            .to_string();
        if trimmed_stem.is_empty() {
            trimmed_stem = "file".into();
        }
        name = format!("{trimmed_stem}{ext}");
        if is_windows_reserved_name(&name) {
            name = format!("_{name}");
        }
    }
    name
}

pub fn safe_dir_segment(input: &str) -> String {
    let mut name: String = input
        .nfc()
        .map(|c| {
            if c.is_control() || "\\/:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    name = name.trim().trim_end_matches(['.', ' ']).into();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        name = "未命名文件夹".into();
    }
    if is_windows_reserved_name(&name) {
        name = format!("_{name}");
    }
    if name.len() > 100 {
        name = trim_utf8(&name, 100)
            .trim_end_matches(['.', ' '])
            .to_string();
        if name.is_empty() {
            name = "未命名文件夹".into();
        }
        if is_windows_reserved_name(&name) {
            name = format!("_{name}");
        }
    }
    name
}

#[cfg(test)]
pub fn join_safe_rel_dir(base: &std::path::Path, segments: &[String]) -> Result<std::path::PathBuf> {
    if !base.is_absolute() {
        return Err(err("INVALID_ARG", "下载根目录必须是绝对路径"));
    }
    let mut out = base.to_path_buf();
    for raw in segments {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let seg = safe_dir_segment(trimmed);
        out.push(seg);
    }
    if !out.starts_with(base) {
        return Err(err("INVALID_ARG", "下载子目录路径无效"));
    }
    Ok(out)
}

fn trim_utf8(s: &str, n: usize) -> &str {
    let mut end = s.len().min(n);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn short_identity_hash(identity: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, identity.as_bytes());
    hex::encode(&digest.as_ref()[..4])
}

/// Case- and normalization-folded key for detecting directory collisions on
/// case-insensitive / Unicode-normalizing filesystems (Windows NTFS, macOS APFS).
pub(crate) fn dir_collision_key(segment: &str) -> String {
    segment.nfc().collect::<String>().to_lowercase()
}

/// Produce a deterministic, cross-platform-safe local directory segment within 100 UTF-8 bytes
/// that disambiguates distinct cloud directories whose sanitized/truncated names collide.
pub(crate) fn disambiguate_dir_segment(raw: &str, identity: &str, attempt: usize) -> String {
    let base = safe_dir_segment(raw);
    let hash = short_identity_hash(identity);
    let suffix = if attempt == 0 {
        format!("_{hash}")
    } else {
        format!("_{hash}_{attempt}")
    };
    let max_prefix = 100usize.saturating_sub(suffix.len());
    let mut prefix = trim_utf8(&base, max_prefix)
        .trim_end_matches(['.', ' '])
        .to_string();
    if prefix.is_empty() {
        prefix = "dir".into();
    }
    let mut out = format!("{prefix}{suffix}");
    if is_windows_reserved_name(&out) {
        let extra_max = 99usize.saturating_sub(suffix.len());
        let p = trim_utf8(&prefix, extra_max).trim_end_matches(['.', ' ']);
        out = format!("_{p}{suffix}");
    }
    out
}

/// Produce a deterministic, sanitized cloud name within 180 UTF-8 bytes for colliding upload
/// subdirectories or files within the same parent folder.
pub(crate) fn disambiguate_upload_name(
    raw: &str,
    preserve_extension: bool,
    attempt: usize,
) -> String {
    let base = safe_name(raw);
    let hash = short_identity_hash(raw);
    let suffix = if attempt == 0 {
        format!("_{hash}")
    } else {
        format!("_{hash}_{attempt}")
    };
    let (stem, ext) = if preserve_extension {
        let ext = std::path::Path::new(&base)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| trim_utf8(s, 19).trim_end_matches(['.', ' ']))
            .filter(|s| !s.is_empty())
            .map(|s| format!(".{s}"))
            .unwrap_or_default();
        let stem = if ext.is_empty() {
            base.as_str()
        } else {
            base.rsplit_once('.').map(|(s, _)| s).unwrap_or(&base)
        };
        (stem, ext)
    } else {
        (base.as_str(), String::new())
    };
    let max_stem = 180usize.saturating_sub(suffix.len() + ext.len());
    let mut trimmed_stem = trim_utf8(stem, max_stem)
        .trim_end_matches(['.', ' '])
        .to_string();
    if trimmed_stem.is_empty() {
        trimmed_stem = "item".into();
    }
    let mut out = format!("{trimmed_stem}{suffix}{ext}");
    if is_windows_reserved_name(&out) {
        let extra_max = 179usize.saturating_sub(suffix.len() + ext.len());
        let p = trim_utf8(&trimmed_stem, extra_max).trim_end_matches(['.', ' ']);
        out = format!("_{p}{suffix}{ext}");
    }
    out
}

#[allow(dead_code)]
pub fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_and_content_range_are_sanitized() {
        assert_eq!(safe_name("../CON.txt"), ".._CON.txt");
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
        assert_eq!(
            content_range("bytes 0-1048575/5000000"),
            Some((0, 1048575, 5000000))
        );
        assert_eq!(content_range("bytes */5000000"), None);
    }

    #[test]
    fn safe_rel_dir_sanitizes_windows_chars_reserved_names_and_traversal() {
        let base = std::env::temp_dir().join("qdl-base");
        let joined = join_safe_rel_dir(
            &base,
            &[
                "2026/Q1:报表*?".into(),
                "..".into(),
                "CON".into(),
                "trailing. ".into(),
            ],
        )
        .unwrap();
        assert!(joined.starts_with(&base));
        let rel: Vec<String> = joined
            .strip_prefix(&base)
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            rel,
            vec!["2026_Q1_报表__", "未命名文件夹", "_CON", "trailing"]
        );
        let deep: Vec<String> = (0..48).map(|i| format!("d{i}")).collect();
        let nested = join_safe_rel_dir(&base, &deep).unwrap();
        assert_eq!(nested.strip_prefix(&base).unwrap().components().count(), deep.len());
    }

    #[test]
    fn n02_windows_reserved_superscript_device_names_are_sanitized_for_files_and_dirs() {
        for raw in [
            "COM¹",
            "COM²",
            "COM³",
            "LPT¹",
            "LPT²",
            "LPT³",
            "com¹",
            "lpt³",
            "COM¹.txt",
            "COM².tar.gz",
            "COM³ .bin",
            "LPT¹.log",
            "LPT².log",
            "LPT³.md",
            "com².txt",
            "lpt¹ .txt",
        ] {
            let file_sanitized = safe_name(raw);
            assert!(
                file_sanitized.starts_with('_'),
                "expected safe_name({raw:?}) to prefix '_', got {file_sanitized:?}"
            );
            let dir_sanitized = safe_dir_segment(raw);
            assert!(
                dir_sanitized.starts_with('_'),
                "expected safe_dir_segment({raw:?}) to prefix '_', got {dir_sanitized:?}"
            );
        }
        // Normal filenames and non-reserved COM/LPT variants must not be altered.
        for normal in [
            "COM0.txt",
            "COM10.txt",
            "COM¹²",
            "COMPASS.txt",
            "LPT0",
            "LPT10.log",
            "my_com¹.txt",
            "report¹.txt",
        ] {
            assert_eq!(safe_name(normal), normal, "normal file {normal:?} altered");
            assert_eq!(
                safe_dir_segment(normal),
                normal,
                "normal dir {normal:?} altered"
            );
        }
    }

    #[test]
    fn disambiguate_helpers_produce_distinct_bounded_names() {
        let long_a = format!("{}甲", "汉".repeat(35));
        let long_b = format!("{}乙", "汉".repeat(35));
        assert_eq!(safe_dir_segment(&long_a), safe_dir_segment(&long_b));
        let da = disambiguate_dir_segment(&long_a, &long_a, 0);
        let db = disambiguate_dir_segment(&long_b, &long_b, 0);
        assert_ne!(da, db);
        assert!(da.len() <= 100);
        assert!(db.len() <= 100);
        assert_eq!(da, disambiguate_dir_segment(&long_a, &long_a, 0));

        let ua = disambiguate_upload_name("Data?A", false, 0);
        let ub = disambiguate_upload_name("Data_A", false, 0);
        assert_ne!(ua, ub);
        assert!(ua.len() <= 180);
        let fa = disambiguate_upload_name("report?1.txt", true, 0);
        assert!(fa.ends_with(".txt"));
        assert!(fa.len() <= 180);
    }
}
