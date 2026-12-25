use serde::Serialize;

#[derive(Debug)]
pub enum AppError {
    FfprobeNotFound,
    FfmpegNotFound,
    #[allow(dead_code)]
    UnsupportedPlatform,
    FfprobeFailed(String),
    EncodingFailed(String),
    Io(String),
    PickerFailed(String),
    InputNotFound(String),
    OutputAlreadyExists(String),
    /// A .squeeze-backup.* from an earlier replace that was interrupted, kept
    /// because recovery couldn't prove the file that replaced it is valid.
    LeftoverBackup(String),
    InvalidVideo(String),
    TargetBitrateTooLow,
    Cancelled,
    InvalidTrimRange,
}

fn missing_engine_message() -> &'static str {
    if cfg!(debug_assertions) {
        "Squeeze's video engine is missing. For local builds, run: npm run setup:ffmpeg"
    } else {
        "Squeeze's video engine is missing. Please reinstall Squeeze."
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::FfprobeNotFound | AppError::FfmpegNotFound => {
                write!(f, "{}", missing_engine_message())
            }
            AppError::UnsupportedPlatform => {
                write!(
                    f,
                    "Squeeze isn't available on this system yet (need Windows x64, Linux x64, or macOS Intel/Apple Silicon)."
                )
            }
            AppError::FfprobeFailed(message) => write!(f, "ffprobe failed: {message}"),
            AppError::EncodingFailed(message) => write!(f, "encode failed: {message}"),
            AppError::Io(message) => write!(f, "{message}"),
            AppError::PickerFailed(message) => write!(f, "file picker failed: {message}"),
            AppError::InputNotFound(path) => write!(f, "couldn't find that file: {path}"),
            AppError::OutputAlreadyExists(path) => {
                write!(f, "output already exists: {path}")
            }
            AppError::LeftoverBackup(path) => write!(
                f,
                "an earlier replace was interrupted, so Squeeze kept a backup of the original at {path}. \
                 Check that it plays, then delete or rename it and try again."
            ),
            AppError::InvalidVideo(message) => {
                write!(f, "that doesn't look like a video: {message}")
            }
            AppError::TargetBitrateTooLow => write!(
                f,
                "video is too long/short to fit the target size with usable quality"
            ),
            AppError::Cancelled => write!(f, "cancelled"),
            AppError::InvalidTrimRange => write!(f, "trim range doesnt make sense"),
        }
    }
}

impl std::error::Error for AppError {}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftover_backup_says_what_to_do() {
        let path = r"C:\vids\clip.squeeze-backup.mp4";
        let message = AppError::LeftoverBackup(path.to_string()).to_string();
        assert!(message.contains(path), "{message}");
        assert!(message.contains("interrupted"), "{message}");
        assert!(message.contains("delete or rename it"), "{message}");
        assert!(!message.contains("already exists"), "{message}");
    }
}
