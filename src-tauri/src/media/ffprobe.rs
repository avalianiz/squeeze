use std::path::Path;

use serde::Deserialize;
use tokio::process::Command;

use crate::error::AppError;
use crate::media::binaries;
use crate::models::Media;

pub async fn probe(path: &Path) -> Result<Media, AppError> {
    if !path.exists() {
        return Err(AppError::InputNotFound(path.display().to_string()));
    }

    let ffprobe = binaries::resolve("ffprobe")?;
    let mut cmd = Command::new(&ffprobe);
    cmd.args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]);
    cmd.arg(path);
    binaries::hide_console(&mut cmd);

    let output = cmd.output().await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            AppError::FfprobeNotFound
        } else {
            AppError::FfprobeFailed(err.to_string())
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(AppError::FfprobeFailed(if message.is_empty() {
            format!("exited with {}", output.status)
        } else {
            message.to_string()
        }));
    }

    let parsed: FfprobeJson = serde_json::from_slice(&output.stdout).map_err(|err| {
        AppError::FfprobeFailed(format!("couldnt parse ffprobe json: {err}"))
    })?;

    media_from_probe(path, parsed)
}

fn media_from_probe(path: &Path, probe: FfprobeJson) -> Result<Media, AppError> {
    let video = probe
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("video"));

    if video.is_none() {
        return Err(AppError::InvalidVideo(
            "no video stream in this file".to_string(),
        ));
    }

    let audio = probe
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("audio"));

    let duration_seconds = probe
        .format
        .as_ref()
        .and_then(|format| format.duration.as_ref())
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|duration| *duration > 0.0)
        .ok_or_else(|| AppError::InvalidVideo("missing duration".to_string()))?;

    let size_bytes = std::fs::metadata(path)
        .map(|meta| meta.len())
        .or_else(|_| {
            probe
                .format
                .as_ref()
                .and_then(|format| format.size.as_ref())
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or(())
        })
        .map_err(|_| AppError::InvalidVideo("missing file size".to_string()))?;

    let video_bitrate_bps = video_bitrate_estimate(&probe.streams, video, size_bytes, duration_seconds);

    Ok(Media {
        path: path.display().to_string(),
        duration_seconds,
        size_bytes,
        width: video.and_then(|stream| stream.width),
        height: video.and_then(|stream| stream.height),
        frame_rate: video.and_then(|stream| {
            stream
                .avg_frame_rate
                .as_deref()
                .or(stream.r_frame_rate.as_deref())
                .and_then(parse_frame_rate)
        }),
        video_codec: video.and_then(|stream| stream.codec_name.clone()),
        pix_fmt: video.and_then(|stream| stream.pix_fmt.clone()),
        color_transfer: video.and_then(|stream| color_tag(&stream.color_transfer)),
        color_primaries: video.and_then(|stream| color_tag(&stream.color_primaries)),
        color_space: video.and_then(|stream| color_tag(&stream.color_space)),
        audio_codec: audio.and_then(|stream| stream.codec_name.clone()),
        audio_track_count: probe
            .streams
            .iter()
            .filter(|stream| stream.codec_type.as_deref() == Some("audio"))
            .count(),
        video_bitrate_bps,
        audio_bitrates_bps: probe
            .streams
            .iter()
            .filter(|stream| stream.codec_type.as_deref() == Some("audio"))
            .map(stream_bitrate)
            .collect(),
        audio_codecs: probe
            .streams
            .iter()
            .filter(|stream| stream.codec_type.as_deref() == Some("audio"))
            .filter_map(|stream| stream.codec_name.clone())
            .collect(),
        container: probe
            .format
            .as_ref()
            .and_then(|format| format.format_name.clone()),
    })
}

fn color_tag(value: &Option<String>) -> Option<String> {
    value.clone().filter(|tag| tag != "unknown")
}

fn stream_bitrate(stream: &FfprobeStream) -> Option<u64> {
    stream
        .bit_rate
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|bps| *bps > 0)
}

/// Audio tracks without a reported bitrate are assumed to be about this.
const ASSUMED_AUDIO_BPS: u64 = 128_000;

fn video_bitrate_estimate(
    streams: &[FfprobeStream],
    video: Option<&FfprobeStream>,
    size_bytes: u64,
    duration_seconds: f64,
) -> Option<u64> {
    let from_stream = video
        .and_then(|stream| stream.bit_rate.as_deref())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|bps| *bps > 0);
    if from_stream.is_some() {
        return from_stream;
    }
    if duration_seconds <= 0.0 {
        return None;
    }
    let total = (size_bytes as f64 * 8.0 / duration_seconds) as u64;
    let audio: u64 = streams
        .iter()
        .filter(|stream| stream.codec_type.as_deref() == Some("audio"))
        .map(|stream| {
            stream
                .bit_rate
                .as_deref()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(ASSUMED_AUDIO_BPS)
        })
        .sum();
    Some(total.saturating_sub(audio)).filter(|bps| *bps > 0)
}

fn parse_frame_rate(value: &str) -> Option<f64> {
    let mut parts = value.split('/');
    let num: f64 = parts.next()?.parse().ok()?;
    let den: f64 = match parts.next() {
        Some(den) => den.parse().ok()?,
        None => 1.0,
    };
    if den == 0.0 {
        None
    } else {
        Some(num / den)
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeJson {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    pix_fmt: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    color_space: Option<String>,
    bit_rate: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    size: Option<String>,
    format_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(kind: &str, bit_rate: Option<&str>) -> FfprobeStream {
        FfprobeStream {
            codec_type: Some(kind.to_string()),
            codec_name: None,
            width: None,
            height: None,
            avg_frame_rate: None,
            r_frame_rate: None,
            pix_fmt: None,
            color_transfer: None,
            color_primaries: None,
            color_space: None,
            bit_rate: bit_rate.map(str::to_string),
        }
    }

    #[test]
    fn video_bitrate_prefers_the_stream() {
        let streams = vec![stream("video", Some("5000000")), stream("audio", Some("128000"))];
        assert_eq!(
            video_bitrate_estimate(&streams, streams.first(), 10_000_000, 10.0),
            Some(5_000_000)
        );
    }

    #[test]
    fn video_bitrate_falls_back_to_file_minus_audio() {
        // 10 MB over 10 s is 8 Mbps; minus 192 kbps of audio.
        let streams = vec![stream("video", None), stream("audio", Some("192000"))];
        assert_eq!(
            video_bitrate_estimate(&streams, streams.first(), 10_000_000, 10.0),
            Some(7_808_000)
        );
        let silent = vec![stream("video", None)];
        assert_eq!(
            video_bitrate_estimate(&silent, silent.first(), 10_000_000, 10.0),
            Some(8_000_000)
        );
    }

    #[test]
    fn frame_rate_fraction() {
        assert_eq!(parse_frame_rate("30/1"), Some(30.0));
        let ntsc = parse_frame_rate("30000/1001").expect("ntsc fps");
        assert!((ntsc - 29.97).abs() < 0.01);
        assert_eq!(parse_frame_rate("0/0"), None);
    }

    #[test]
    fn audio_bitrates_per_track() {
        let probe = FfprobeJson {
            streams: vec![
                stream("video", Some("5000000")),
                stream("audio", Some("96000")),
                stream("audio", None),
            ],
            format: Some(FfprobeFormat {
                duration: Some("10.0".to_string()),
                size: Some("10000000".to_string()),
                format_name: None,
            }),
        };
        let media = media_from_probe(Path::new("missing-file.mp4"), probe).expect("media");
        assert_eq!(media.audio_track_count, 2);
        assert_eq!(media.audio_bitrates_bps, [Some(96_000), None]);
    }
}
