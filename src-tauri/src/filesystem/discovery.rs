use std::path::{Path, PathBuf};

use crate::error::AppError;

/// Only what the bundled ffmpeg can open (scripts/ffmpeg/configure-flags.sh):
/// 3gp, 3g2 and f4v go through its mov demuxer, .ts, .mts and .m2ts through
/// mpegts, .mpg, .mpeg and .vob through mpegps.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "webm", "avi", "m4v", "wmv", "asf", "flv", "f4v", "3gp", "3g2", "ts",
    "mts", "m2ts", "mpg", "mpeg", "vob", "ogv", "mxf", "dv",
];

/// MPEG-TS packets start with this sync byte.
const TS_SYNC_BYTE: u8 = 0x47;

pub fn path_key(path: &str) -> String {
    let normalized = path.replace('/', "\\");
    #[cfg(windows)]
    {
        normalized.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

pub fn same_path(a: &str, b: &str) -> bool {
    path_key(a) == path_key(b)
}

pub fn discover_videos(root: &Path) -> Result<Vec<PathBuf>, AppError> {
    if !root.is_dir() {
        return Err(AppError::InputNotFound(root.display().to_string()));
    }

    let mut found = Vec::new();
    let entries = std::fs::read_dir(root).map_err(|e| {
        AppError::Io(format!("cant read {}: {e}", root.display()))
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| AppError::Io(e.to_string()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| AppError::Io(e.to_string()))?;

        if file_type.is_file() && is_source_video(&path) {
            found.push(path);
        }
    }

    found.sort();
    Ok(found)
}

/// Extension-only check for files the user explicitly picked.
/// Folder discovery still skips Squeeze outputs via [`is_source_video`].
pub fn has_video_extension(path: &Path) -> bool {
    let ext = match path.extension().and_then(|e| e.to_str()) {
        Some(e) => e.to_ascii_lowercase(),
        None => return false,
    };
    VIDEO_EXTENSIONS.iter().any(|ok| *ok == ext)
}

fn is_source_video(path: &Path) -> bool {
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n.to_ascii_lowercase(),
        None => return false,
    };

    if is_squeeze_generated_name(&name) {
        return false;
    }

    if name.ends_with(".ts") {
        // A folder of TypeScript sources should not turn into a queue of
        // broken videos: only take .ts files that start like MPEG-TS.
        return starts_with_ts_sync(path);
    }

    has_video_extension(path)
}

fn starts_with_ts_sync(path: &Path) -> bool {
    use std::io::Read;
    let mut first = [0u8; 1];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut first))
        .map(|_| first[0] == TS_SYNC_BYTE)
        .unwrap_or(false)
}

fn is_squeeze_generated_name(file_name_lower: &str) -> bool {
    if file_name_lower.contains(".tmp-compressed.")
        || file_name_lower.contains(".squeeze-backup.")
    {
        return true;
    }

    let stem = match file_name_lower.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => file_name_lower,
    };

    stem_has_generated_suffix(stem, "-squeezed")
        || stem_has_generated_suffix(stem, "-trimmed")
        || stem_has_generated_suffix(stem, "-muted")
}

fn stem_has_generated_suffix(stem: &str, suffix: &str) -> bool {
    if stem.ends_with(suffix) {
        return stem.len() > suffix.len();
    }

    let marker = format!("{suffix}-");
    if let Some(idx) = stem.rfind(&marker) {
        let after = &stem[idx + marker.len()..];
        return !after.is_empty() && after.chars().all(|c| c.is_ascii_digit());
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_squeezed_and_trimmed_outputs() {
        assert!(!is_source_video(Path::new("clip-squeezed.mp4")));
        assert!(!is_source_video(Path::new("clip-squeezed-2.mp4")));
        assert!(!is_source_video(Path::new("clip-trimmed.mp4")));
        assert!(!is_source_video(Path::new("clip-trimmed-3.mp4")));
        assert!(!is_source_video(Path::new("clip-muted.mp4")));
        assert!(!is_source_video(Path::new("clip-muted-2.mp4")));
        assert!(!is_source_video(Path::new("clip.tmp-compressed.mp4")));
        assert!(!is_source_video(Path::new("clip.squeeze-backup.mp4")));
    }

    #[test]
    fn keeps_user_names_with_similar_words() {
        assert!(is_source_video(Path::new("clip.mp4")));
        assert!(is_source_video(Path::new("CLIP.MKV")));
        assert!(is_source_video(Path::new("my-trimmed-clips.mp4")));
        assert!(is_source_video(Path::new("squeezed-raw-take.mp4")));
        assert!(is_source_video(Path::new("clip-trimmed-final.mp4")));
    }

    #[test]
    fn accepts_phone_camcorder_and_disc_formats() {
        assert!(has_video_extension(Path::new("VID_0001.3gp")));
        assert!(has_video_extension(Path::new("clip.3G2")));
        assert!(has_video_extension(Path::new("IMG_0001.MOV")));
        for ext in ["ts", "mts", "m2ts", "mpg", "mpeg", "vob", "ogv", "mxf", "dv"] {
            assert!(has_video_extension(Path::new(&format!("clip.{ext}"))), "{ext}");
        }
        for ext in ["txt", "jpg", "wav", "srt"] {
            assert!(!has_video_extension(Path::new(&format!("clip.{ext}"))), "{ext}");
        }
    }

    #[test]
    fn folder_scan_skips_typescript_named_ts() {
        let dir = std::env::temp_dir().join(format!("squeeze-ts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.ts"), "export const x = 1;\n").unwrap();
        let mut packet = vec![TS_SYNC_BYTE];
        packet.resize(188, 0xff);
        std::fs::write(dir.join("capture.ts"), &packet).unwrap();
        let found = discover_videos(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, vec![dir.join("capture.ts")]);
    }

    #[test]
    fn path_keys_match_slash_and_case() {
        assert!(same_path(r"C:\Clips\Peak\a.mp4", r"c:/clips/peak/a.mp4"));
    }
}
