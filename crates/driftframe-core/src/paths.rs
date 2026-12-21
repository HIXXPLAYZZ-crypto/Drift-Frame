use std::path::{Path, PathBuf};

/// Validates that a user/API-supplied path is a safe, existing local regular file.
/// Rejects remote URLs, UNC/device paths (Windows), control characters, directories, and empty files.
pub fn validate_local_video_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("File path is empty.".to_string());
    }
    if trimmed.len() > 1024 {
        return Err("File path exceeds maximum allowed length.".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("File path contains invalid control characters.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("ftp://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("\\\\.\\")
        || lower.starts_with("\\\\?\\unc\\")
    {
        return Err("Remote URLs and device paths are not permitted; choose a local file.".to_string());
    }
    if trimmed.starts_with("\\\\") && !trimmed.starts_with("\\\\?\\") {
        return Err("UNC network paths are not permitted; choose a local file.".to_string());
    }
    let p = Path::new(trimmed);
    if !p.exists() {
        return Err(format!("File does not exist: {trimmed}"));
    }
    let canon = std::fs::canonicalize(p)
        .map_err(|e| format!("Failed to resolve path '{trimmed}': {e}"))?;
    let meta = std::fs::metadata(&canon)
        .map_err(|e| format!("Failed to inspect file '{trimmed}': {e}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file.".to_string());
    }
    if meta.len() == 0 {
        return Err("File is empty (0 bytes).".to_string());
    }
    // Strip Windows verbatim prefix `\\?\` when passing to FFmpeg/display strings.
    let s = canon.to_string_lossy().to_string();
    if let Some(stripped) = s.strip_prefix("\\\\?\\") {
        if stripped.starts_with("UNC\\") || stripped.starts_with("unc\\") {
            return Err("Network UNC paths are not permitted.".to_string());
        }
        Ok(PathBuf::from(stripped))
    } else {
        Ok(canon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_urls_unc_empty_and_control_chars() {
        assert!(validate_local_video_path("").is_err());
        assert!(validate_local_video_path("http://example.com/a.mp4").is_err());
        assert!(validate_local_video_path("https://example.com/a.mp4").is_err());
        assert!(validate_local_video_path("file:///tmp/a.mp4").is_err());
        assert!(validate_local_video_path("rtsp://cam/stream").is_err());
        assert!(validate_local_video_path("\\\\server\\share\\a.mp4").is_err());
        assert!(validate_local_video_path("\\\\.\\PhysicalDrive0").is_err());
        assert!(validate_local_video_path("C:\\a.mp4\n").is_err());
    }
}
