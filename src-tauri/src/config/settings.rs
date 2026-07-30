//! Persisting user-toggleable settings back into `~/.cc-remote/config.toml`.
//!
//! The file is hand-edited and holds app secrets, so writes are surgical:
//! `toml_edit` preserves unrelated keys, comments, and ordering, and the write
//! goes through a temp file + rename so a crash mid-write cannot leave the
//! config truncated.

use std::path::Path;

use tracing::warn;

/// Read a boolean under `[general]`, falling back to `default` when the file,
/// the section, or the key is absent, malformed, or not a boolean.
pub fn read_flag(path: &Path, key: &str, default: bool) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return default;
    };
    let Ok(doc) = content.parse::<toml_edit::Document>() else {
        warn!("Config at {:?} is not valid TOML; using defaults", path);
        return default;
    };
    doc.get("general")
        .and_then(|g| g.get(key))
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// Set a boolean under `[general]`, leaving every other key in the file — the
/// neighbouring flag included — untouched.
pub fn write_flag(path: &Path, key: &str, enabled: bool) -> Result<(), String> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        // A missing config is fine — start an empty document rather than failing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read config: {}", e)),
    };

    let mut doc = content
        .parse::<toml_edit::Document>()
        .map_err(|e| format!("parse config: {}", e))?;

    // Create [general] if absent, but never clobber an existing table.
    if !doc.contains_key("general") {
        doc["general"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    doc["general"][key] = toml_edit::value(enabled);

    atomic_write(path, doc.to_string().as_bytes())
}

/// Read an integer under `[general]`, clamped into `min..=max`. Falls back to
/// `default` when the file, the section, or the key is absent, malformed, or not
/// an integer — a hand-edited config must never be able to disable a timeout.
pub fn read_int(path: &Path, key: &str, default: u64, min: u64, max: u64) -> u64 {
    let Ok(content) = std::fs::read_to_string(path) else {
        return default.clamp(min, max);
    };
    let Ok(doc) = content.parse::<toml_edit::Document>() else {
        warn!("Config at {:?} is not valid TOML; using defaults", path);
        return default.clamp(min, max);
    };
    let raw = doc
        .get("general")
        .and_then(|g| g.get(key))
        .and_then(|v| v.as_integer());
    match raw {
        Some(n) if n >= 0 => (n as u64).clamp(min, max),
        Some(n) => {
            warn!("Config {} is negative ({}), using default", key, n);
            default.clamp(min, max)
        }
        None => default.clamp(min, max),
    }
}

/// Set an integer under `[general]`, leaving every other key in the file — the
/// neighbouring flags and platform secrets included — untouched.
pub fn write_int(path: &Path, key: &str, value: u64) -> Result<(), String> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        // A missing config is fine — start an empty document rather than failing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read config: {}", e)),
    };

    let mut doc = content
        .parse::<toml_edit::Document>()
        .map_err(|e| format!("parse config: {}", e))?;

    if !doc.contains_key("general") {
        doc["general"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    doc["general"][key] = toml_edit::value(value as i64);

    atomic_write(path, doc.to_string().as_bytes())
}

/// Write via a sibling temp file + rename, so readers see either the old file or
/// the new one — never a half-written config that would drop the app's secrets.
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("config path has no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create config dir: {}", e))?;

    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("write temp config: {}", e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("replace config: {}", e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config in the shape of the real one, secrets included.
    const EXISTING: &str = r#"[general]
hook_port = 23399

# Keep this comment.
[platforms.feishu-main]
type = "feishu"
app_id = "cli_aa8425e8ca395cb1"
app_secret = "s3cret"
chat_id = "oc_abc"
"#;

    fn write_config(dir: &tempfile::TempDir, content: &str) -> std::path::PathBuf {
        let path = dir.path().join("config.toml");
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn defaults_when_the_file_does_not_exist() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // Act / Assert
        assert!(read_flag(&path, "prevent_sleep", true));
        assert!(!read_flag(&path, "prevent_sleep", false));
    }

    #[test]
    fn defaults_when_the_key_is_absent() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act / Assert
        assert!(read_flag(&path, "prevent_sleep", true));
        assert!(read_flag(&path, "log_to_file", true));
    }

    #[test]
    fn round_trips_both_values() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act / Assert
        write_flag(&path, "prevent_sleep", false).unwrap();
        assert!(!read_flag(&path, "prevent_sleep", true), "false did not persist");

        write_flag(&path, "prevent_sleep", true).unwrap();
        assert!(read_flag(&path, "prevent_sleep", false), "true did not persist");
    }

    #[test]
    fn writing_one_flag_leaves_the_other_intact() {
        // Arrange — the two toggles share the [general] table, so a write that
        // rebuilt the table would silently reset the neighbouring flag.
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);
        write_flag(&path, "log_to_file", true).unwrap();

        // Act
        write_flag(&path, "prevent_sleep", false).unwrap();

        // Assert
        assert!(read_flag(&path, "log_to_file", false), "log_to_file was clobbered");
        assert!(!read_flag(&path, "prevent_sleep", true));
        assert!(std::fs::read_to_string(&path).unwrap().contains("hook_port = 23399"));
    }

    #[test]
    fn preserves_secrets_comments_and_unrelated_keys() {
        // Arrange — the whole reason for toml_edit: a naive serialize-and-write
        // would drop the comment and could reorder or lose platform credentials.
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act
        write_flag(&path, "prevent_sleep", true).unwrap();

        // Assert
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("hook_port = 23399"), "lost hook_port:\n{}", after);
        assert!(after.contains("# Keep this comment."), "lost comment:\n{}", after);
        assert!(after.contains(r#"app_secret = "s3cret""#), "lost secret:\n{}", after);
        assert!(after.contains(r#"app_id = "cli_aa8425e8ca395cb1""#));
        assert!(after.contains("prevent_sleep = true"), "did not write key:\n{}", after);
    }

    #[test]
    fn creates_the_file_and_the_general_table_when_missing() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // Act
        write_flag(&path, "log_to_file", true).unwrap();

        // Assert
        assert!(read_flag(&path, "log_to_file", false));
    }

    #[test]
    fn leaves_no_temp_file_behind() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act
        write_flag(&path, "prevent_sleep", true).unwrap();

        // Assert — a stray config.toml.tmp would confuse anyone inspecting the dir.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {:?}", leftovers);
    }

    #[test]
    fn refuses_to_write_over_a_malformed_config() {
        // Arrange — better to fail loudly than to overwrite a file we cannot
        // parse, which would destroy whatever the user was mid-edit on.
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "this is not = = toml");

        // Act
        let result = write_flag(&path, "prevent_sleep", true);

        // Assert
        assert!(result.is_err(), "malformed config was overwritten");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is not = = toml");
    }

    #[test]
    fn a_non_boolean_value_falls_back_to_the_default() {
        // Arrange — a hand-edited config may hold a string or number here.
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nlog_to_file = \"yes\"\n");

        // Act / Assert
        assert!(read_flag(&path, "log_to_file", true));
        assert!(!read_flag(&path, "log_to_file", false));
    }

    #[test]
    fn int_round_trips() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act
        write_int(&path, "clarify_timeout_secs", 120).unwrap();

        // Assert
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 120);
    }

    #[test]
    fn int_defaults_when_the_key_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_defaults_when_the_file_does_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_above_the_maximum_is_clamped() {
        // 590 的上限来自 CC hook 的 timeout=600；读出更大的值只会让我们白等
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = 99999\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_below_the_minimum_is_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = 1\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 30);
    }

    #[test]
    fn a_non_integer_value_falls_back_to_the_default() {
        // 手改过的配置里这里可能是字符串
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = \"ten minutes\"\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn writing_an_int_preserves_secrets_comments_and_flags() {
        // 与 bool 版同一理由：整个 toml_edit 的存在就是为了不丢注释和密钥
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);
        write_flag(&path, "log_to_file", true).unwrap();

        write_int(&path, "clarify_timeout_secs", 300).unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("hook_port = 23399"), "lost hook_port:\n{}", after);
        assert!(after.contains("# Keep this comment."), "lost comment:\n{}", after);
        assert!(after.contains(r#"app_secret = "s3cret""#), "lost secret:\n{}", after);
        assert!(read_flag(&path, "log_to_file", false), "log_to_file was clobbered");
    }

    #[test]
    fn int_creates_the_file_and_the_general_table_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_int(&path, "clarify_timeout_secs", 60).unwrap();
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 60);
    }

    #[test]
    fn int_refuses_to_write_over_a_malformed_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "this is not = = toml");
        assert!(write_int(&path, "clarify_timeout_secs", 60).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is not = = toml");
    }
}
