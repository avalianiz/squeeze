use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Media {
    pub path: String,
    pub duration_seconds: f64,
    pub size_bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub video_codec: Option<String>,
    /// Pixel format of the first video stream, such as yuv420p or yuv420p10le.
    #[serde(default)]
    pub pix_fmt: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_track_count: usize,
    /// Average video bitrate of the source, from the stream if ffprobe has it,
    /// otherwise the file's average minus its audio.
    #[serde(default)]
    pub video_bitrate_bps: Option<u64>,
    /// Bitrate of each audio track in stream order, None where ffprobe has
    /// no figure (common in mkv and webm).
    #[serde(default)]
    pub audio_bitrates_bps: Vec<Option<u64>>,
}
