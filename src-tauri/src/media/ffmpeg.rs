use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::error::AppError;
use crate::filesystem::discovery::same_path;
use crate::filesystem::output::{
    backup_path, beside_original_unique, replace_final_path, retry_temp_path, temp_path,
};
use crate::media::binaries;
use crate::media::bitrate::{
    audio_track_bitrates, h264_equivalent_bps, plan_for_source, retry_plan, BitratePlan,
    SourceInfo,
};
use crate::media::ffprobe;
use crate::models::{
    CompressResult, CompressionSettings, JobKind, Media, OutputMode, TrimRange,
};

/// Used when the user picks "Full". Phones play high frame rate clips as slow
/// motion, so even "Full" stops at 60.
pub const DEFAULT_FPS_CAP: u32 = 60;

pub async fn run_job<F>(
    path: &Path,
    settings: &CompressionSettings,
    output_mode: OutputMode,
    trim: Option<TrimRange>,
    output_name: Option<String>,
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<CompressResult, AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    // Before anything looks at `path`: a crash mid-replace leaves the video
    // only as its .squeeze-backup, and the job would fail as "not found".
    recover_orphaned_backup(path, output_name.as_deref()).await?;

    match kind {
        JobKind::Squeeze => {
            compress_job(
                path,
                settings,
                output_mode,
                trim,
                output_name.as_deref(),
                cancel,
                on_progress,
            )
            .await
        }
        JobKind::Trim => {
            trim_job(
                path,
                settings,
                output_mode,
                trim,
                output_name.as_deref(),
                cancel,
                on_progress,
            )
            .await
        }
    }
}

async fn compress_job<F>(
    path: &Path,
    settings: &CompressionSettings,
    output_mode: OutputMode,
    trim: Option<TrimRange>,
    output_name: Option<&str>,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<CompressResult, AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    if cancel.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    if !path.exists() {
        return Err(AppError::InputNotFound(path.display().to_string()));
    }

    let media = ffprobe::probe(path).await?;

    if let Some(ref range) = trim {
        range.validate(media.duration_seconds)?;
    }

    let active_trim = trim
        .as_ref()
        .filter(|range| !range.covers_whole(media.duration_seconds));

    let encode_duration = match active_trim {
        Some(range) => range.duration(),
        None => media.duration_seconds,
    };

    let needs_trim = active_trim.is_some();

    if media.size_bytes <= settings.target_size_bytes
        && !edits_change_file(&media, settings, needs_trim)
    {
        on_progress(encode_duration, encode_duration, 100.0);
        return Ok(CompressResult {
            output_path: media.path,
            output_size_bytes: media.size_bytes,
            skipped: true,
            note: None,
            retried: false,
        });
    }

    let source = SourceInfo {
        video_bitrate_bps: media.video_bitrate_bps,
        has_audio: Some(media.audio_track_count > 0),
        video_codec: media.video_codec.as_deref(),
    };
    let plan = plan_for_source(encode_duration, settings, source)?;
    check_replace_possible(path, output_mode, output_name)?;
    let temp = temp_path(path);

    let stats = first_pass(
        path,
        &temp,
        settings,
        &plan,
        encode_duration,
        active_trim,
        &media,
        cancel.clone(),
        &|elapsed, total, pct| on_progress(elapsed, total, pct * FIRST_PASS_SHARE),
    )
    .await?;
    let first_share = if stats.is_some() { FIRST_PASS_SHARE } else { 0.0 };

    encode_to(
        path,
        &temp,
        settings,
        &plan,
        encode_duration,
        active_trim,
        &media,
        stats.as_ref(),
        cancel.clone(),
        &|elapsed, total, pct| {
            on_progress(elapsed, total, first_share * 100.0 + pct * (1.0 - first_share))
        },
    )
    .await?;

    let mut size = std::fs::metadata(&temp)
        .map(|m| m.len())
        .map_err(|e| AppError::Io(format!("couldn't read temp output: {e}")))?;

    let mut retried = false;
    if size > settings.target_size_bytes {
        if cancel.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&temp);
            return Err(AppError::Cancelled);
        }
        // The first result stays on disk until the second one beats it: on a
        // long video it can be an hour of work.
        let retry_temp = retry_temp_path(path);
        let retry = retry_plan(&plan, size, settings.target_size_bytes, encode_duration);
        let outcome = encode_to(
            path,
            &retry_temp,
            settings,
            &retry,
            encode_duration,
            active_trim,
            &media,
            stats.as_ref(),
            cancel.clone(),
            &on_progress,
        )
        .await;
        match outcome {
            Ok(()) => {
                retried = true;
                let retry_size = std::fs::metadata(&retry_temp).map(|m| m.len());
                match retry_size {
                    Ok(bytes) if bytes < size => {
                        if let Err(e) = std::fs::rename(&retry_temp, &temp) {
                            let _ = std::fs::remove_file(&retry_temp);
                            let _ = std::fs::remove_file(&temp);
                            return Err(AppError::Io(format!(
                                "couldn't move output into place: {e}"
                            )));
                        }
                        size = bytes;
                    }
                    _ => {
                        let _ = std::fs::remove_file(&retry_temp);
                    }
                }
            }
            Err(AppError::Cancelled) => {
                let _ = std::fs::remove_file(&temp);
                return Err(AppError::Cancelled);
            }
            Err(err) if !settings.keep_over_target => {
                let _ = std::fs::remove_file(&temp);
                return Err(err);
            }
            Err(_) => {}
        }
    }

    if cancel.load(Ordering::SeqCst) {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::Cancelled);
    }

    let over_target = size > settings.target_size_bytes;
    if over_target && (!settings.keep_over_target || size >= media.size_bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::EncodingFailed(format!(
            "{:.1} MB after retry, over the {:.0} MB target",
            size as f64 / (1024.0 * 1024.0),
            settings.target_size_bytes as f64 / (1024.0 * 1024.0)
        )));
    }

    // A miss never overwrites the original; it is saved next to it instead.
    let kept_original = over_target && output_mode == OutputMode::Replace;
    let final_mode = if kept_original {
        OutputMode::CopyBeside
    } else {
        output_mode
    };
    let final_out = finalize_output(path, &temp, final_mode, output_name, "-squeezed")?;

    on_progress(encode_duration, encode_duration, 100.0);

    let note = if kept_original {
        Some("Original kept because this missed the target".to_string())
    } else if retried && !over_target {
        Some("Took two tries to fit".to_string())
    } else {
        None
    };

    Ok(CompressResult {
        output_path: final_out.display().to_string(),
        output_size_bytes: size,
        skipped: false,
        note,
        retried,
    })
}

async fn trim_job<F>(
    path: &Path,
    settings: &CompressionSettings,
    output_mode: OutputMode,
    trim: Option<TrimRange>,
    output_name: Option<&str>,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<CompressResult, AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    if cancel.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    if !path.exists() {
        return Err(AppError::InputNotFound(path.display().to_string()));
    }

    let media = ffprobe::probe(path).await?;
    let mute = settings.mute_audio;
    let active_trim = match trim {
        Some(range) => {
            range.validate(media.duration_seconds)?;
            if range.covers_whole(media.duration_seconds) {
                None
            } else {
                Some(range)
            }
        }
        None => None,
    };

    if active_trim.is_none() && !mute {
        return Err(AppError::EncodingFailed(
            "move the trim handles or mute audio".to_string(),
        ));
    }

    let duration = active_trim
        .as_ref()
        .map(TrimRange::duration)
        .unwrap_or(media.duration_seconds);
    check_replace_possible(path, output_mode, output_name)?;
    let temp = temp_path(path);

    // A stream copy can only cut on keyframes. Short clips often have one
    // keyframe at the start, so the copy comes back as the full file. Keep the
    // copy when it lands on the requested duration; otherwise re-encode that
    // span at the source bitrate (no target-size squeeze). A cut that starts
    // after 0 is re-encoded immediately, because a keyframe seek can return
    // the right length from the wrong part of the file.
    // A copy also keeps the source's frame rate, pixel format and codecs, so it
    // is only safe when those already play everywhere.
    let copy_is_safe = source_plays_everywhere(&media)
        && video_copies_into_mp4(&media)
        && active_trim
            .as_ref()
            .map(|range| range.start_seconds <= 0.05)
            .unwrap_or(true);

    let mut exact = false;
    let mut copied = false;
    if copy_is_safe {
        match copy_edit_to(
            path,
            &temp,
            &media,
            active_trim.as_ref(),
            mute,
            duration,
            cancel.clone(),
            &on_progress,
        )
        .await
        {
            Ok(()) => {
                copied = output_matches(&temp, active_trim.as_ref(), mute, duration).await;
                if !copied {
                    let _ = std::fs::remove_file(&temp);
                }
            }
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(_) => {
                let _ = std::fs::remove_file(&temp);
            }
        }
    }

    if !copied {
        exact = true;
        exact_edit_to(
            path,
            &temp,
            &media,
            active_trim.as_ref(),
            mute,
            duration,
            cancel.clone(),
            &on_progress,
        )
        .await?;
        if !output_matches(&temp, active_trim.as_ref(), mute, duration).await {
            let _ = std::fs::remove_file(&temp);
            return Err(AppError::EncodingFailed(
                "trim or mute did not land in the output".to_string(),
            ));
        }
    }

    if cancel.load(Ordering::SeqCst) {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::Cancelled);
    }

    let size = std::fs::metadata(&temp)
        .map(|m| m.len())
        .map_err(|e| AppError::Io(format!("couldn't read temp output: {e}")))?;

    let suffix = if active_trim.is_some() {
        "-trimmed"
    } else {
        "-muted"
    };
    let final_out = finalize_output(path, &temp, output_mode, output_name, suffix)?;

    on_progress(duration, duration, 100.0);

    let note = if exact && active_trim.is_some() {
        Some("Exact cut (re-encoded)".to_string())
    } else {
        None
    };

    Ok(CompressResult {
        output_path: final_out.display().to_string(),
        output_size_bytes: size,
        skipped: false,
        note,
        retried: false,
    })
}

fn finalize_output(
    path: &Path,
    temp: &Path,
    output_mode: OutputMode,
    output_name: Option<&str>,
    suffix: &str,
) -> Result<std::path::PathBuf, AppError> {
    match output_mode {
        OutputMode::CopyBeside => {
            let dest = beside_original_unique(path, output_name, suffix);
            std::fs::rename(temp, &dest).map_err(|e| {
                let _ = std::fs::remove_file(temp);
                AppError::Io(format!("couldn't move output into place: {e}"))
            })?;
            Ok(dest)
        }
        OutputMode::Replace => finalize_replace(path, temp, output_name),
    }
}

/// Why a replace can't happen, if it can't. Checked before encoding too, so a
/// long encode isn't thrown away at the end.
fn replace_blocker(original: &Path, output_name: Option<&str>) -> Option<AppError> {
    let backup = backup_path(original);
    // Left over from a crash that recovery couldn't settle safely.
    if backup.exists() {
        return Some(AppError::LeftoverBackup(backup.display().to_string()));
    }
    let final_path = replace_final_path(original, output_name);
    let replaces_in_place = same_path(&final_path.to_string_lossy(), &original.to_string_lossy());
    if !replaces_in_place && final_path.exists() {
        return Some(AppError::OutputAlreadyExists(final_path.display().to_string()));
    }
    None
}

fn check_replace_possible(
    path: &Path,
    output_mode: OutputMode,
    output_name: Option<&str>,
) -> Result<(), AppError> {
    if output_mode != OutputMode::Replace {
        return Ok(());
    }
    match replace_blocker(path, output_name) {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn finalize_replace(
    original: &Path,
    temp: &Path,
    output_name: Option<&str>,
) -> Result<std::path::PathBuf, AppError> {
    let final_path = replace_final_path(original, output_name);
    let backup = backup_path(original);

    if let Some(err) = replace_blocker(original, output_name) {
        let _ = std::fs::remove_file(temp);
        return Err(err);
    }

    if same_path(
        &final_path.to_string_lossy(),
        &original.to_string_lossy(),
    ) {
        std::fs::rename(original, &backup).map_err(|e| {
            let _ = std::fs::remove_file(temp);
            AppError::Io(format!("couldn't back up original: {e}"))
        })?;

        if let Err(e) = std::fs::rename(temp, &final_path) {
            let _ = std::fs::rename(&backup, original);
            let _ = std::fs::remove_file(temp);
            return Err(AppError::Io(format!("couldn't replace original: {e}")));
        }

        let _ = std::fs::remove_file(&backup);
        return Ok(final_path);
    }

    std::fs::rename(original, &backup).map_err(|e| {
        let _ = std::fs::remove_file(temp);
        AppError::Io(format!("couldn't back up original: {e}"))
    })?;

    if let Err(e) = std::fs::rename(temp, &final_path) {
        let _ = std::fs::rename(&backup, original);
        let _ = std::fs::remove_file(temp);
        return Err(AppError::Io(format!("couldn't write replacement: {e}")));
    }

    let _ = std::fs::remove_file(&backup);
    Ok(final_path)
}

#[derive(Debug, PartialEq, Eq)]
enum Recovery {
    /// The video only exists as the backup: put it back.
    Restore,
    /// The replacement landed at the original's path and plays: the backup
    /// is the old original and can go.
    DeleteBackup,
    /// Anything else. Keep the backup; finalize_replace refuses to overwrite it.
    Keep,
}

fn recovery_action(original_exists: bool, final_is_original: bool, original_valid: bool) -> Recovery {
    if !original_exists {
        Recovery::Restore
    } else if final_is_original && original_valid {
        Recovery::DeleteBackup
    } else {
        Recovery::Keep
    }
}

/// Settles a .squeeze-backup.* left by a crashed replace. A backup is only
/// deleted when a valid final file is in place.
async fn recover_orphaned_backup(original: &Path, output_name: Option<&str>) -> Result<(), AppError> {
    let backup = backup_path(original);
    if !backup.exists() {
        return Ok(());
    }

    let original_exists = original.exists();
    let final_is_original = same_path(
        &replace_final_path(original, output_name).to_string_lossy(),
        &original.to_string_lossy(),
    );
    let original_valid = original_exists
        && final_is_original
        && ffprobe::probe(original).await.is_ok();

    match recovery_action(original_exists, final_is_original, original_valid) {
        Recovery::Restore => std::fs::rename(&backup, original).map_err(|e| {
            AppError::Io(format!(
                "couldn't restore backup {} to {}: {e}",
                backup.display(),
                original.display()
            ))
        }),
        Recovery::DeleteBackup => std::fs::remove_file(&backup).map_err(|e| {
            AppError::Io(format!(
                "couldn't remove leftover backup {}: {e}",
                backup.display()
            ))
        }),
        Recovery::Keep => Ok(()),
    }
}

async fn output_matches(
    output: &Path,
    trim: Option<&TrimRange>,
    mute: bool,
    requested_seconds: f64,
) -> bool {
    let Ok(probed) = ffprobe::probe(output).await else {
        return false;
    };
    if mute && probed.audio_codec.is_some() {
        return false;
    }
    let requested = trim
        .map(TrimRange::duration)
        .unwrap_or(requested_seconds);
    duration_matches(requested, probed.duration_seconds)
}

/// Whether the requested edits would change a file that already fits the
/// target. If not, the file is left alone.
fn edits_change_file(media: &Media, settings: &CompressionSettings, needs_trim: bool) -> bool {
    if needs_trim {
        return true;
    }
    if settings.mute_audio && media.audio_track_count > 0 {
        return true;
    }
    if exceeds_resolution_cap(media, settings) {
        return true;
    }
    !source_plays_everywhere_at(media, settings.max_fps.unwrap_or(DEFAULT_FPS_CAP))
}

/// Orientation does not matter: the cap is a long side and a short side, same
/// as the scale filter, so the coded size works for rotated clips too.
fn exceeds_resolution_cap(media: &Media, settings: &CompressionSettings) -> bool {
    let (max_w, max_h) = (settings.max_width, settings.max_height);
    if max_w.is_none() && max_h.is_none() {
        return false;
    }
    let (Some(w), Some(h)) = (media.width, media.height) else {
        return true;
    };
    match (max_w, max_h) {
        (Some(mw), Some(mh)) => w.max(h) > mw.max(mh) || w.min(h) > mw.min(mh),
        (Some(mw), None) => w > mw,
        (None, Some(mh)) => h > mh,
        (None, None) => false,
    }
}

/// 8-bit 4:2:0 at no more than 60 fps. Anything else gets re-encoded so phones
/// can hardware decode it and don't play it as slow motion.
fn source_plays_everywhere(media: &Media) -> bool {
    source_plays_everywhere_at(media, DEFAULT_FPS_CAP)
}

fn source_plays_everywhere_at(media: &Media, fps_cap: u32) -> bool {
    let fps_ok = media
        .frame_rate
        .map(|fps| !exceeds_fps_cap(fps, fps_cap))
        .unwrap_or(false);
    fps_ok && is_8bit_420(media.pix_fmt.as_deref())
}

fn is_8bit_420(pix_fmt: Option<&str>) -> bool {
    matches!(pix_fmt, Some("yuv420p") | Some("yuvj420p"))
}

fn exceeds_fps_cap(source_fps: f64, cap: u32) -> bool {
    source_fps > cap as f64 + 0.01
}

/// Never raises the frame rate. The probed average decides whether to add the
/// filter at all, because variable frame rate phone clips can report a bogus
/// r_frame_rate (what the filter's source_fps sees). The min() is the fallback
/// for when ffprobe gave no rate.
fn fps_filter(max_fps: Option<u32>, source_fps: Option<f64>) -> Option<String> {
    let cap = max_fps.unwrap_or(DEFAULT_FPS_CAP);
    match source_fps {
        Some(fps) if !exceeds_fps_cap(fps, cap) => None,
        _ => Some(format!("fps='min(source_fps,{cap})'")),
    }
}

/// Where to seek for a cut, or None when it starts at the beginning. AVI and
/// FLV files can't seek to 0 ("could not seek to position 0.000") and the
/// output then starts and ends in the wrong place, so a cut from 0 just reads
/// from the start.
fn seek_start(trim: Option<&TrimRange>) -> Option<f64> {
    trim.map(|range| range.start_seconds)
        .filter(|start| *start > 0.0005)
}

/// Containers with an index that lets an input seek land on the keyframe
/// before the cut. MPEG-TS, MPEG-PS and Ogg have none: an input seek there
/// can skip the keyframe the cut needs and lose the video, so those decode
/// from the start and cut on the output side.
fn seeks_by_index(media: &Media) -> bool {
    media.container.as_deref().is_some_and(|name| {
        name.split(',').any(|n| {
            matches!(n, "mov" | "mp4" | "matroska" | "webm" | "avi" | "asf" | "flv")
        })
    })
}

/// Moves an input `-ss` to just after the input. ffmpeg then decodes from the
/// start and drops everything before the cut: slower, but exact in any
/// container.
fn seek_after_input(mut args: Vec<String>) -> Vec<String> {
    let (Some(seek), Some(input)) = (
        args.iter().position(|a| a == "-ss"),
        args.iter().position(|a| a == "-i"),
    ) else {
        return args;
    };
    if seek > input || seek + 1 >= args.len() {
        return args;
    }
    let value = args.remove(seek + 1);
    args.remove(seek);
    let input = input - 2;
    args.insert(input + 2, value);
    args.insert(input + 2, "-ss".to_string());
    args
}

fn duration_matches(requested: f64, actual: f64) -> bool {
    (actual - requested).abs() <= 0.35
}

/// `audio_bps` is the source audio to take off the file's average, or 0 when
/// the output drops the audio.
fn source_video_bitrate_bps(size_bytes: u64, duration_seconds: f64, audio_bps: u64) -> u64 {
    let duration = duration_seconds.max(0.1);
    let total = (size_bytes as f64) * 8.0 / duration;
    let video = total - audio_bps as f64;
    video.clamp(200_000.0, 80_000_000.0).round() as u64
}

/// Video bitrate for an exact cut: the probed source rate (the file estimate
/// when ffprobe had none, less `audio_off` of audio), scaled by codec the same
/// way the squeeze cap is.
fn exact_video_bitrate_bps(media: &Media, audio_off: u64) -> u64 {
    let source_bps = media.video_bitrate_bps.unwrap_or_else(|| {
        source_video_bitrate_bps(media.size_bytes, media.duration_seconds, audio_off)
    });
    h264_equivalent_bps(source_bps, media.video_codec.as_deref()).clamp(200_000, 80_000_000)
}

/// Exact cuts re-encode audio to AAC at about the source's rate, so a short
/// cut doesn't come out bigger than that part of the source. Copying would
/// keep opus, vorbis or pcm in an mp4, which phones often can't play.
const EXACT_AUDIO_MAX_BPS: u64 = 160_000;
const EXACT_AUDIO_MIN_BPS: u64 = 64_000;
/// For tracks ffprobe has no bitrate for; same guess as the size estimate.
const EXACT_AUDIO_UNKNOWN_BPS: u64 = 128_000;

fn exact_audio_bitrates(media: &Media) -> Vec<u64> {
    (0..media.audio_track_count)
        .map(|track| {
            media
                .audio_bitrates_bps
                .get(track)
                .copied()
                .flatten()
                .map(|bps| bps.clamp(EXACT_AUDIO_MIN_BPS, EXACT_AUDIO_MAX_BPS))
                .unwrap_or(EXACT_AUDIO_UNKNOWN_BPS)
        })
        .collect()
}

/// What the source spends on audio, for taking it off the file's average.
fn source_audio_bps(media: &Media) -> u64 {
    (0..media.audio_track_count)
        .map(|track| {
            media
                .audio_bitrates_bps
                .get(track)
                .copied()
                .flatten()
                .unwrap_or(EXACT_AUDIO_UNKNOWN_BPS)
        })
        .sum()
}

async fn copy_edit_to<F>(
    input: &Path,
    output: &Path,
    media: &Media,
    trim: Option<&TrimRange>,
    mute: bool,
    duration_seconds: f64,
    cancel: Arc<AtomicBool>,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    let args = copy_edit_args(input, output, media, trim, mute);
    run_ffmpeg(&args, output, duration_seconds, cancel, on_progress).await
}

/// Video codecs a trim may copy into the mp4 as they are. Anything else (VP8,
/// VP9, AV1, MPEG-4 Part 2, MJPEG, WMV, FLV1, ...) either doesn't fit in an mp4
/// or won't play on phones and Apple devices, so it is re-encoded.
const COPY_VIDEO_CODECS: &[&str] = &["h264", "hevc"];

/// Audio codecs a trim may copy. PCM, ALAC, FLAC, Opus, Vorbis and AC-3 do go
/// into an mp4, but many players then show the video with no sound (PCM comes
/// out as "ipcm"), so those are re-encoded to AAC even when the video is copied.
const COPY_AUDIO_CODECS: &[&str] = &["aac", "mp3"];

/// What a re-encoded audio track gets inside an otherwise copied trim.
const COPY_REENCODE_AUDIO_BPS: u32 = 160_000;

/// AVI keeps no presentation timestamps, so H.264 with B-frames copied out of
/// it lands in the mp4 with broken timing. Only containers that carry them are
/// copied from.
fn video_copies_into_mp4(media: &Media) -> bool {
    let codec_ok = media
        .video_codec
        .as_deref()
        .is_some_and(|codec| COPY_VIDEO_CODECS.contains(&codec));
    let container_ok = media.container.as_deref().is_some_and(|name| {
        name.split(',')
            .any(|n| matches!(n, "mov" | "mp4" | "matroska" | "flv"))
    });
    codec_ok && container_ok
}

fn audio_copies_into_mp4(media: &Media) -> bool {
    media
        .audio_codecs
        .iter()
        .all(|codec| COPY_AUDIO_CODECS.contains(&codec.as_str()))
}

fn copy_edit_args(
    input: &Path,
    output: &Path,
    media: &Media,
    trim: Option<&TrimRange>,
    mute: bool,
) -> Vec<String> {
    let mut args = vec!["-y".to_string()];

    if let Some(start) = seek_start(trim) {
        args.push("-ss".to_string());
        args.push(format!("{start:.3}"));
    }

    args.extend([
        "-i".to_string(),
        input.display().to_string(),
    ]);

    if let Some(range) = trim {
        args.push("-t".to_string());
        args.push(format!("{:.3}", range.duration()));
    }

    args.extend(["-map".to_string(), "0:v:0".to_string()]);
    if mute {
        args.push("-an".to_string());
    } else {
        args.extend(["-map".to_string(), "0:a?".to_string()]);
    }

    args.extend(["-c".to_string(), "copy".to_string()]);
    if media.video_codec.as_deref() == Some("hevc") {
        // Apple only plays HEVC in an mp4 tagged hvc1; mkv sources and
        // ffmpeg's default give hev1.
        args.extend(["-tag:v".to_string(), "hvc1".to_string()]);
    }
    if !mute && !audio_copies_into_mp4(media) {
        args.extend([
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            COPY_REENCODE_AUDIO_BPS.to_string(),
        ]);
    }
    args.extend([
        "-avoid_negative_ts".to_string(),
        "make_zero".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-nostats".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        output.display().to_string(),
    ]);
    args
}

async fn exact_edit_to<F>(
    input: &Path,
    output: &Path,
    media: &Media,
    trim: Option<&TrimRange>,
    mute: bool,
    duration_seconds: f64,
    cancel: Arc<AtomicBool>,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    let keep_audio = !mute && media.audio_track_count > 0;
    let audio_off = if keep_audio { source_audio_bps(media) } else { 0 };
    let video_bps = exact_video_bitrate_bps(media, audio_off);
    let audio_rates = exact_audio_bitrates(media);
    let mut args = exact_edit_args(
        input,
        output,
        video_bps,
        trim,
        mute,
        media.frame_rate,
        &audio_rates,
    );
    if !seeks_by_index(media) {
        args = seek_after_input(args);
    }
    args = add_filters(args, &tone_map_filters(media));
    run_ffmpeg(&args, output, duration_seconds, cancel, on_progress).await
}

fn exact_edit_args(
    input: &Path,
    output: &Path,
    video_bps: u64,
    trim: Option<&TrimRange>,
    mute: bool,
    source_fps: Option<f64>,
    audio_bps: &[u64],
) -> Vec<String> {
    let mut args = vec!["-y".to_string()];
    if let Some(start) = seek_start(trim) {
        // Input seek plus a decode is frame-accurate, unlike a stream copy.
        args.push("-ss".to_string());
        args.push(format!("{start:.3}"));
    }
    args.extend([
        "-i".to_string(),
        input.display().to_string(),
    ]);
    if let Some(range) = trim {
        args.push("-t".to_string());
        args.push(format!("{:.3}", range.duration()));
    }

    args.extend(["-map".to_string(), "0:v:0".to_string()]);
    if mute {
        args.push("-an".to_string());
    } else {
        args.extend(["-map".to_string(), "0:a?".to_string()]);
    }

    args.extend([
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "veryfast".to_string(),
        "-b:v".to_string(),
        video_bps.to_string(),
        "-maxrate".to_string(),
        video_bps.to_string(),
        "-bufsize".to_string(),
        (video_bps * 2).to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        // Keep every frame's timestamp. The default can drop frames from
        // phone clips with irregular frame timing. When the fps filter runs,
        // its output is already constant rate.
        "-fps_mode".to_string(),
        "passthrough".to_string(),
    ]);

    let mut filters = vec![DEINTERLACE_FILTER.to_string()];
    filters.extend(fps_filter(None, source_fps));
    args.push("-vf".to_string());
    args.push(filters.join(","));

    if !mute {
        args.extend(["-c:a".to_string(), "aac".to_string()]);
        for (track, rate) in audio_bps.iter().enumerate() {
            args.push(format!("-b:a:{track}"));
            args.push(rate.to_string());
        }
    }

    args.extend([
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-nostats".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        output.display().to_string(),
    ]);
    args
}

async fn encode_to<F>(
    input: &Path,
    output: &Path,
    settings: &CompressionSettings,
    plan: &BitratePlan,
    duration_seconds: f64,
    trim: Option<&TrimRange>,
    media: &Media,
    stats: Option<&PassStats>,
    cancel: Arc<AtomicBool>,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    if output.exists() {
        let _ = std::fs::remove_file(output);
    }

    let mut args = encode_args(
        input,
        output,
        settings,
        plan,
        trim,
        media.audio_track_count,
        media.frame_rate,
    );
    if !seeks_by_index(media) {
        args = seek_after_input(args);
    }
    args = add_filters(args, &tone_map_filters(media));
    if let Some(stats) = stats {
        args = second_pass_args(args, plan, stats);
    }
    run_ffmpeg(&args, output, duration_seconds, cancel, on_progress).await
}

/// How much of the progress bar the first pass gets. x264 runs it with faster
/// settings, but it still decodes the whole source.
const FIRST_PASS_SHARE: f64 = 0.35;

/// x264's notes on every frame, written by the first pass and read by the
/// second. In its own temp folder, removed when this is dropped.
struct PassStats {
    dir: PathBuf,
}

impl PassStats {
    fn create() -> io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("squeeze-pass-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn log_prefix(&self) -> String {
        self.dir.join("x264").display().to_string()
    }
}

impl Drop for PassStats {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Stats bytes per pixel per frame, measured on a 1080p clip.
const STATS_BYTES_PER_PIXEL: f64 = 0.0047;
/// Past this (about an hour of 1080p60) one pass is used instead, so a long
/// video doesn't fill the system drive.
const MAX_STATS_BYTES: f64 = 2_000_000_000.0;

fn stats_bytes(media: &Media, settings: &CompressionSettings, duration_seconds: f64) -> f64 {
    let mut pixels = media.width.unwrap_or(1920) as f64 * media.height.unwrap_or(1080) as f64;
    if let (Some(w), Some(h)) = (settings.max_width, settings.max_height) {
        pixels = pixels.min(w as f64 * h as f64);
    }
    let cap = settings.max_fps.unwrap_or(DEFAULT_FPS_CAP) as f64;
    let fps = media.frame_rate.unwrap_or(cap).min(cap);
    pixels * fps * duration_seconds * STATS_BYTES_PER_PIXEL
}

/// Reads through the video once, so the real encode knows which parts are hard
/// and can spend the bits there. None means encode in one pass: the stats would
/// be too big, or the pass failed. A source that can't be encoded then fails
/// again in the real encode, which reports why.
async fn first_pass<F>(
    input: &Path,
    output: &Path,
    settings: &CompressionSettings,
    plan: &BitratePlan,
    duration_seconds: f64,
    trim: Option<&TrimRange>,
    media: &Media,
    cancel: Arc<AtomicBool>,
    on_progress: &F,
) -> Result<Option<PassStats>, AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    if stats_bytes(media, settings, duration_seconds) > MAX_STATS_BYTES {
        return Ok(None);
    }
    let Ok(stats) = PassStats::create() else {
        return Ok(None);
    };
    let mut args = first_pass_args(input, settings, plan, trim, media.frame_rate, &stats);
    if !seeks_by_index(media) {
        args = seek_after_input(args);
    }
    match run_ffmpeg(&args, output, duration_seconds, cancel, on_progress).await {
        Ok(()) => Ok(Some(stats)),
        Err(AppError::Cancelled) => Err(AppError::Cancelled),
        Err(_) => Ok(None),
    }
}

/// The encode without audio or an output file. HDR is not converted here: it
/// is slow, and the pass finds the same hard parts without it.
fn first_pass_args(
    input: &Path,
    settings: &CompressionSettings,
    plan: &BitratePlan,
    trim: Option<&TrimRange>,
    source_fps: Option<f64>,
    stats: &PassStats,
) -> Vec<String> {
    let mut settings = settings.clone();
    settings.mute_audio = true;
    let mut args = encode_args(input, Path::new("-"), &settings, plan, trim, 0, source_fps);
    // Only the mp4 muxer knows this option.
    if let Some(at) = args.iter().position(|a| a == "-movflags") {
        args.drain(at..at + 2);
    }
    args = pass_args(args, plan, stats, 1);
    let end = args.len() - 1;
    args.splice(end..end, ["-f".to_string(), "null".to_string()]);
    args
}

fn second_pass_args(args: Vec<String>, plan: &BitratePlan, stats: &PassStats) -> Vec<String> {
    pass_args(args, plan, stats, 2)
}

/// Bursts stay within what H.264 level 4.1 allows, the most that older phones
/// decode.
const MAX_BURST_BPS: u32 = 25_000_000;

/// Turns one-pass arguments into one of two passes. With the whole video known
/// up front the size still lands on target when hard scenes may go to three
/// times the average.
fn pass_args(mut args: Vec<String>, plan: &BitratePlan, stats: &PassStats, pass: u8) -> Vec<String> {
    let average = plan.video_bitrate_bps;
    let burst = average.saturating_mul(3).min(MAX_BURST_BPS).max(average);
    for (flag, value) in [("-maxrate", burst), ("-bufsize", burst.saturating_mul(2))] {
        if let Some(at) = args.iter().position(|a| a == flag) {
            args[at + 1] = value.to_string();
        }
    }
    let end = args.len() - 1;
    args.splice(
        end..end,
        [
            "-pass".to_string(),
            pass.to_string(),
            "-passlogfile".to_string(),
            stats.log_prefix(),
        ],
    );
    args
}

/// Converts HDR (HLG and PQ, what recent phones record) to normal color. Left
/// alone, 8-bit H.264 with HDR tags looks washed out in most players. Empty
/// for everything else.
fn tone_map_filters(media: &Media) -> Vec<String> {
    let hdr = matches!(
        media.color_transfer.as_deref(),
        Some("arib-std-b67" | "smpte2084")
    );
    if !hdr {
        return Vec::new();
    }
    let mut filters = Vec::new();
    // zscale refuses to guess missing tags. HDR video is BT.2020.
    if media.color_primaries.is_none() {
        filters.push("setparams=color_primaries=bt2020".to_string());
    }
    if media.color_space.is_none() {
        filters.push("setparams=colorspace=bt2020nc".to_string());
    }
    // Brightness notes for HDR screens would be wrong on the converted video.
    // White is 203 nits (ITU-R BT.2408), highlights go up to 1000.
    filters.extend(
        [
            "sidedata=mode=delete:type=MASTERING_DISPLAY_METADATA",
            "sidedata=mode=delete:type=CONTENT_LIGHT_LEVEL",
            "zscale=p=bt709:t=linear:npl=203",
            "format=gbrpf32le",
            "tonemap=mobius:desat=0:peak=4.93",
            "zscale=t=bt709:m=bt709:r=limited",
            "format=yuv420p",
        ]
        .map(String::from),
    );
    filters
}

/// Adds filters after the ones already there, so they run on the scaled video.
fn add_filters(mut args: Vec<String>, filters: &[String]) -> Vec<String> {
    if let Some(at) = args.iter().position(|a| a == "-vf") {
        for filter in filters {
            args[at + 1].push(',');
            args[at + 1].push_str(filter);
        }
    }
    args
}

fn encode_args(
    input: &Path,
    output: &Path,
    settings: &CompressionSettings,
    plan: &BitratePlan,
    trim: Option<&TrimRange>,
    audio_tracks: usize,
    source_fps: Option<f64>,
) -> Vec<String> {
    let video_b = plan.video_bitrate_bps.to_string();
    let mute = settings.mute_audio || plan.audio_bitrate_bps == 0;

    let mut args = vec!["-y".to_string()];

    // Seeking on the input skips straight to the cut instead of decoding from
    // the start. While transcoding it is still frame accurate.
    if let Some(start) = seek_start(trim) {
        args.push("-ss".to_string());
        args.push(format!("{start:.3}"));
    }

    args.extend(["-i".to_string(), input.display().to_string()]);

    if let Some(range) = trim {
        args.push("-t".to_string());
        args.push(format!("{:.3}", range.duration()));
    }

    args.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
    ]);

    if mute {
        args.push("-an".to_string());
    } else {
        args.extend([
            "-map".to_string(),
            "0:a?".to_string(),
        ]);
    }

    args.extend([
        "-c:v".to_string(),
        "libx264".to_string(),
        "-b:v".to_string(),
        video_b,
        "-maxrate".to_string(),
        plan.video_bitrate_bps.to_string(),
        "-bufsize".to_string(),
        (plan.video_bitrate_bps * 2).to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        // Keep every frame's timestamp. The default can drop frames from
        // phone clips with irregular frame timing. When the fps filter runs,
        // its output is already constant rate.
        "-fps_mode".to_string(),
        "passthrough".to_string(),
    ]);

    if !mute {
        args.extend([
            "-c:a".to_string(),
            "aac".to_string(),
        ]);
        let rates = audio_track_bitrates(plan.audio_bitrate_bps, audio_tracks);
        for (track, rate) in rates.iter().enumerate() {
            args.push(format!("-b:a:{track}"));
            args.push(rate.to_string());
        }
    }

    args.extend([
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-nostats".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
    ]);

    args.push("-vf".to_string());
    args.push(video_filters(settings, source_fps).join(","));

    args.push(output.display().to_string());

    args
}

/// Deinterlaces only the frames the decoder marks interlaced (camcorder
/// .mts, DV, DVD and broadcast captures) and passes progressive frames
/// through untouched, so it is safe on every input. One frame out per frame
/// in keeps the frame rate.
const DEINTERLACE_FILTER: &str = "bwdif=mode=send_frame:deint=interlaced";

fn video_filters(settings: &CompressionSettings, source_fps: Option<f64>) -> Vec<String> {
    // Before scaling: deinterlacing needs the original field lines.
    let mut filters: Vec<String> = vec![DEINTERLACE_FILTER.to_string()];
    if let (Some(w), Some(h)) = (settings.max_width, settings.max_height) {
        // The cap is a long side and a short side, so a portrait 1080x1920 at
        // 720p becomes 720x1280 instead of 406x720.
        let long = w.max(h);
        let short = w.min(h);
        filters.push(format!(
            "scale=w='if(gt(ih,iw),min({short},iw),min({long},iw))':h='if(gt(ih,iw),min({long},ih),min({short},ih))':force_original_aspect_ratio=decrease:force_divisible_by=2"
        ));
    } else if let Some(w) = settings.max_width {
        filters.push(format!("scale='min({w},iw)':-2"));
    } else if let Some(h) = settings.max_height {
        filters.push(format!("scale=-2:'min({h},ih)'"));
    }
    if let Some(fps) = fps_filter(settings.max_fps, source_fps) {
        filters.push(fps);
    }
    filters
}

async fn run_ffmpeg<F>(
    args: &[String],
    output: &Path,
    duration_seconds: f64,
    cancel: Arc<AtomicBool>,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(f64, f64, f64) + Send + Sync,
{
    let ffmpeg = binaries::resolve("ffmpeg")?;

    if output.exists() {
        let _ = std::fs::remove_file(output);
    }

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(args);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    binaries::hide_console(&mut cmd);

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            AppError::FfmpegNotFound
        } else {
            AppError::EncodingFailed(err.to_string())
        }
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::EncodingFailed("missing ffmpeg stdout".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::EncodingFailed("missing ffmpeg stderr".to_string()))?;

    let stderr_task = tauri::async_runtime::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut tail = String::new();
        // The tail gets cleared as it grows, and the line that says why can
        // come long before the end, so it is kept on its own.
        let mut undecodable = None;
        while let Ok(Some(line)) = lines.next_line().await {
            if undecodable.is_none() {
                undecodable = undecodable_stream(&line);
            }
            if tail.len() > 2000 {
                tail.clear();
            }
            tail.push_str(&line);
            tail.push('\n');
        }
        (tail, undecodable)
    });

    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill().await;
            let _ = std::fs::remove_file(output);
            return Err(AppError::Cancelled);
        }

        if let Some(elapsed) = parse_out_time_seconds(&line) {
            let pct = if duration_seconds > 0.0 {
                ((elapsed / duration_seconds) * 100.0).clamp(0.0, 99.0)
            } else {
                0.0
            };
            on_progress(elapsed, duration_seconds, pct);
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| AppError::EncodingFailed(e.to_string()))?;

    let (stderr_tail, undecodable) = stderr_task.await.unwrap_or_default();

    if cancel.load(Ordering::SeqCst) {
        let _ = std::fs::remove_file(output);
        return Err(AppError::Cancelled);
    }

    if !status.success() {
        let _ = std::fs::remove_file(output);
        if let Some(reason) = undecodable {
            return Err(AppError::EncodingFailed(reason));
        }
        let msg = stderr_tail.trim();
        return Err(AppError::EncodingFailed(if msg.is_empty() {
            format!("exited with {status}")
        } else {
            msg.chars()
                .rev()
                .take(400)
                .collect::<String>()
                .chars()
                .rev()
                .collect()
        }));
    }

    Ok(())
}

/// A plain reason when an ffmpeg log line says a stream can't be decoded by
/// the bundled build, instead of the cryptic tail of the log. Two shapes:
/// no decoder at all (e.g. wavpack audio, magicyuv video), or a decoder that
/// needs hardware Squeeze doesn't use (the native av1 decoder, should it ever
/// be picked over dav1d).
fn undecodable_stream(line: &str) -> Option<String> {
    let kind = if line.contains("[aist#") {
        "audio"
    } else if line.contains("[vist#") {
        "video"
    } else {
        return None;
    };
    let codec = if let Some((_, codec)) = line.split_once("no decoder found for: ") {
        codec.trim().to_string()
    } else if line.contains("Error submitting packet to decoder: Function not implemented") {
        let (_, rest) = line.split_once("[dec:")?;
        rest.split([' ', ']']).next()?.to_string()
    } else {
        return None;
    };
    let hint = if kind == "audio" {
        " Turn on Mute audio to keep just the video."
    } else {
        ""
    };
    Some(format!(
        "Squeeze can't decode this file's {kind} ({codec}).{hint}"
    ))
}

// ffmpeg out_time_ms is often microseconds despite the name.
fn parse_out_time_seconds(line: &str) -> Option<f64> {
    if let Some(value) = line.strip_prefix("out_time_ms=") {
        let us: f64 = value.parse().ok()?;
        return Some(us / 1_000_000.0);
    }
    if let Some(value) = line.strip_prefix("out_time_us=") {
        let us: f64 = value.parse().ok()?;
        return Some(us / 1_000_000.0);
    }
    if let Some(value) = line.strip_prefix("out_time=") {
        return parse_hms(value);
    }
    None
}

fn parse_hms(value: &str) -> Option<f64> {
    let mut parts = value.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    }

    fn pos(args: &[String], flag: &str) -> usize {
        args.iter().position(|a| a == flag).expect(flag)
    }

    fn plan(video: u32, audio: u32) -> BitratePlan {
        BitratePlan {
            video_bitrate_bps: video,
            audio_bitrate_bps: audio,
        }
    }

    fn trim(start: f64, end: f64) -> TrimRange {
        TrimRange {
            start_seconds: start,
            end_seconds: end,
        }
    }

    #[test]
    fn encode_args_basic_shape() {
        let settings = CompressionSettings::default_target();
        let args = encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 128_000),
            None,
            1,
            Some(30.0),
        );
        assert_eq!(arg_after(&args, "-i"), Some("in.mp4"));
        assert_eq!(arg_after(&args, "-c:v"), Some("libx264"));
        assert_eq!(arg_after(&args, "-b:v"), Some("2000000"));
        assert_eq!(arg_after(&args, "-bufsize"), Some("4000000"));
        assert_eq!(arg_after(&args, "-b:a:0"), Some("128000"));
        assert_eq!(args.last().map(String::as_str), Some("out.mp4"));
        assert!(!args.iter().any(|a| a == "-an"));
    }

    #[test]
    fn two_passes_share_everything_but_the_output() {
        let stats = PassStats::create().expect("stats dir");
        let settings = CompressionSettings::default_target();
        let p = plan(2_000_000, 128_000);
        let first = first_pass_args(Path::new("in.mp4"), &settings, &p, None, Some(30.0), &stats);
        let second = second_pass_args(
            encode_args(Path::new("in.mp4"), Path::new("out.mp4"), &settings, &p, None, 1, Some(30.0)),
            &p,
            &stats,
        );
        for flag in ["-vf", "-b:v", "-maxrate", "-bufsize", "-pix_fmt", "-fps_mode", "-passlogfile"] {
            assert_eq!(arg_after(&first, flag), arg_after(&second, flag), "{flag}");
        }
        assert_eq!(arg_after(&first, "-pass"), Some("1"));
        assert_eq!(arg_after(&second, "-pass"), Some("2"));
        assert_eq!(arg_after(&second, "-maxrate"), Some("6000000"));
        assert_eq!(arg_after(&second, "-bufsize"), Some("12000000"));
        assert_eq!(first[first.len() - 3..], ["-f", "null", "-"]);
        assert!(first.iter().any(|a| a == "-an"));
        assert!(!first.iter().any(|a| a == "-movflags" || a == "-c:a"));
        assert_eq!(second.last().map(String::as_str), Some("out.mp4"));
        assert_eq!(arg_after(&second, "-b:a:0"), Some("128000"));

        let dir = stats.dir.clone();
        assert!(dir.is_dir());
        drop(stats);
        assert!(!dir.exists());
    }

    #[test]
    fn bursts_stay_within_what_phones_decode() {
        let stats = PassStats::create().expect("stats dir");
        let args = ["-maxrate", "0", "-bufsize", "0", "out.mp4"].map(String::from).to_vec();
        let at = |bps| arg_after(&pass_args(args.clone(), &plan(bps, 0), &stats, 2), "-maxrate").map(str::to_string);
        assert_eq!(at(20_000_000).as_deref(), Some("25000000"));
        assert_eq!(at(40_000_000).as_deref(), Some("40000000"));
    }

    #[test]
    fn very_long_videos_use_one_pass() {
        let m = media(Some(60.0), None);
        let settings = CompressionSettings::default_target();
        assert!(stats_bytes(&m, &settings, 600.0) < MAX_STATS_BYTES);
        assert!(stats_bytes(&m, &settings, 3.0 * 3600.0) > MAX_STATS_BYTES);
    }

    #[test]
    fn only_hdr_is_tone_mapped() {
        let mut m = media(Some(30.0), Some("yuv420p10le"));
        assert!(tone_map_filters(&m).is_empty());
        m.color_transfer = Some("bt709".to_string());
        assert!(tone_map_filters(&m).is_empty());

        m.color_primaries = Some("bt2020".to_string());
        m.color_space = Some("bt2020nc".to_string());
        for transfer in ["arib-std-b67", "smpte2084"] {
            m.color_transfer = Some(transfer.to_string());
            let filters = tone_map_filters(&m).join(",");
            assert!(filters.contains("tonemap="), "{transfer}");
            assert!(!filters.contains("setparams"), "{transfer}");
        }
        m.color_space = None;
        assert_eq!(tone_map_filters(&m)[0], "setparams=colorspace=bt2020nc");

        let args = add_filters(["-vf", "scale=2:2", "out.mp4"].map(String::from).to_vec(), &tone_map_filters(&m));
        assert!(arg_after(&args, "-vf").expect("vf").starts_with("scale=2:2,setparams="));
    }

    #[test]
    fn encode_args_mute_drops_audio() {
        let mut settings = CompressionSettings::default_target();
        settings.mute_audio = true;
        let args = encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 0),
            None,
            1,
            Some(30.0),
        );
        assert!(args.iter().any(|a| a == "-an"));
        assert!(!args.iter().any(|a| a == "-c:a"));
    }

    #[test]
    fn encode_args_seek_on_input() {
        let settings = CompressionSettings::default_target();
        let args = encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 128_000),
            Some(&trim(5.0, 8.0)),
            1,
            Some(30.0),
        );
        assert_eq!(arg_after(&args, "-ss"), Some("5.000"));
        assert_eq!(arg_after(&args, "-t"), Some("3.000"));
        assert!(pos(&args, "-ss") < pos(&args, "-i"));
        assert!(pos(&args, "-t") > pos(&args, "-i"));
    }

    fn media(fps: Option<f64>, pix_fmt: Option<&str>) -> Media {
        Media {
            path: "in.mp4".to_string(),
            duration_seconds: 10.0,
            size_bytes: 10_000_000,
            width: Some(1920),
            height: Some(1080),
            frame_rate: fps,
            video_codec: Some("h264".to_string()),
            pix_fmt: pix_fmt.map(str::to_string),
            color_transfer: None,
            color_primaries: None,
            color_space: None,
            audio_codec: Some("aac".to_string()),
            audio_track_count: 1,
            video_bitrate_bps: Some(8_000_000),
            audio_bitrates_bps: vec![Some(128_000)],
            audio_codecs: vec!["aac".to_string()],
            container: Some("mov,mp4,m4a,3gp,3g2,mj2".to_string()),
        }
    }

    #[test]
    fn output_seek_for_containers_without_an_index() {
        let trim = TrimRange { start_seconds: 1.5, end_seconds: 3.0 };
        let args = exact_edit_args(Path::new("in.ts"), Path::new("out.mp4"), 1_000_000, Some(&trim), false, Some(25.0), &[128_000]);
        assert_eq!(&args[..5], ["-y", "-ss", "1.500", "-i", "in.ts"]);
        let moved = seek_after_input(args);
        assert_eq!(&moved[..7], ["-y", "-i", "in.ts", "-ss", "1.500", "-t", "1.500"]);
        assert_eq!(moved.iter().filter(|a| *a == "-ss").count(), 1);
        // Nothing to move without a seek.
        let plain = exact_edit_args(Path::new("in.ts"), Path::new("out.mp4"), 1_000_000, None, false, Some(25.0), &[128_000]);
        assert_eq!(seek_after_input(plain.clone()), plain);

        let mut m = media(Some(25.0), Some("yuv420p"));
        assert!(seeks_by_index(&m));
        for name in ["mpegts", "mpeg", "ogg"] {
            m.container = Some(name.to_string());
            assert!(!seeks_by_index(&m), "{name}");
        }
        m.container = Some("matroska,webm".to_string());
        assert!(seeks_by_index(&m));
        m.container = None;
        assert!(!seeks_by_index(&m));
    }

    #[test]
    fn fps_is_capped_but_never_raised() {
        assert_eq!(fps_filter(None, Some(30.0)), None);
        assert_eq!(fps_filter(None, Some(59.94)), None);
        assert_eq!(fps_filter(None, Some(60.0)), None);
        assert_eq!(
            fps_filter(None, Some(120.0)).as_deref(),
            Some("fps='min(source_fps,60)'")
        );
        assert_eq!(
            fps_filter(Some(30), Some(60.0)).as_deref(),
            Some("fps='min(source_fps,30)'")
        );
        assert_eq!(fps_filter(Some(30), Some(24.0)), None);
        // Unknown rate: the expression keeps it from going up.
        assert_eq!(
            fps_filter(None, None).as_deref(),
            Some("fps='min(source_fps,60)'")
        );
    }

    #[test]
    fn encode_args_force_yuv420p_and_cap_fps() {
        let settings = CompressionSettings::default_target();
        let args = encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 128_000),
            None,
            1,
            Some(120.0),
        );
        assert_eq!(arg_after(&args, "-pix_fmt"), Some("yuv420p"));
        assert_eq!(
            arg_after(&args, "-vf"),
            Some("bwdif=mode=send_frame:deint=interlaced,fps='min(source_fps,60)'")
        );
    }

    #[test]
    fn exact_args_cap_fps() {
        let args = exact_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            3_000_000,
            None,
            true,
            Some(120.0),
            &[],
        );
        assert_eq!(
            arg_after(&args, "-vf"),
            Some("bwdif=mode=send_frame:deint=interlaced,fps='min(source_fps,60)'")
        );
    }

    #[test]
    fn copy_only_for_8bit_420_at_60_or_less() {
        assert!(source_plays_everywhere(&media(Some(30.0), Some("yuv420p"))));
        assert!(source_plays_everywhere(&media(Some(60.0), Some("yuvj420p"))));
        assert!(!source_plays_everywhere(&media(Some(120.0), Some("yuv420p"))));
        assert!(!source_plays_everywhere(&media(Some(30.0), Some("yuv420p10le"))));
        assert!(!source_plays_everywhere(&media(Some(30.0), Some("yuv422p"))));
        assert!(!source_plays_everywhere(&media(None, Some("yuv420p"))));
        assert!(!source_plays_everywhere(&media(Some(30.0), None)));
    }

    #[test]
    fn scale_caps_long_and_short_side() {
        let mut settings = CompressionSettings::default_target();
        settings.max_width = Some(1280);
        settings.max_height = Some(720);
        let filters = video_filters(&settings, Some(30.0));
        assert_eq!(
            filters,
            [DEINTERLACE_FILTER, "scale=w='if(gt(ih,iw),min(720,iw),min(1280,iw))':h='if(gt(ih,iw),min(1280,ih),min(720,ih))':force_original_aspect_ratio=decrease:force_divisible_by=2"]
        );
        settings.max_width = Some(1920);
        settings.max_height = Some(1080);
        let filters = video_filters(&settings, Some(30.0));
        assert!(filters[1].starts_with("scale=w='if(gt(ih,iw),min(1080,iw),min(1920,iw))'"));
    }

    #[test]
    fn small_file_skipped_only_when_nothing_changes() {
        let settings = CompressionSettings::default_target();
        let plain = media(Some(30.0), Some("yuv420p"));
        assert!(!edits_change_file(&plain, &settings, false));
        assert!(edits_change_file(&plain, &settings, true));

        let mut muted = settings.clone();
        muted.mute_audio = true;
        assert!(edits_change_file(&plain, &muted, false));
        let mut silent = plain.clone();
        silent.audio_track_count = 0;
        silent.audio_codec = None;
        assert!(!edits_change_file(&silent, &muted, false));

        let mut p720 = settings.clone();
        p720.max_width = Some(1280);
        p720.max_height = Some(720);
        assert!(edits_change_file(&plain, &p720, false));
        let mut small = plain.clone();
        small.width = Some(720);
        small.height = Some(1280);
        assert!(!edits_change_file(&small, &p720, false));

        assert!(edits_change_file(&media(Some(120.0), Some("yuv420p")), &settings, false));
        let mut fps30 = settings.clone();
        fps30.max_fps = Some(30);
        assert!(edits_change_file(&media(Some(60.0), Some("yuv420p")), &fps30, false));
        assert!(edits_change_file(&media(Some(30.0), Some("yuv420p10le")), &settings, false));
    }

    #[test]
    fn backup_deleted_only_beside_a_valid_final() {
        // Crash after the original became the backup.
        assert_eq!(recovery_action(false, true, false), Recovery::Restore);
        assert_eq!(recovery_action(false, false, false), Recovery::Restore);
        // Crash after the replacement landed at the original's path.
        assert_eq!(recovery_action(true, true, true), Recovery::DeleteBackup);
        // Something is there but it doesn't probe as a video.
        assert_eq!(recovery_action(true, true, false), Recovery::Keep);
        // The final went elsewhere, so whatever is at the path isn't ours.
        assert_eq!(recovery_action(true, false, false), Recovery::Keep);
    }

    #[test]
    fn replace_refuses_a_leftover_backup() {
        let dir = std::env::temp_dir().join(format!("squeeze-leftover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("clip.mp4");
        let temp = temp_path(&original);
        let backup = backup_path(&original);
        std::fs::write(&original, b"original").unwrap();
        std::fs::write(&temp, b"new").unwrap();
        std::fs::write(&backup, b"older original").unwrap();

        let result = finalize_replace(&original, &temp, None);
        let leftover = matches!(&result, Err(AppError::LeftoverBackup(p)) if p == &backup.display().to_string());
        let original_kept = std::fs::read(&original).ok();
        let backup_kept = std::fs::read(&backup).ok();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(leftover, "{result:?}");
        assert_eq!(original_kept.as_deref(), Some(&b"original"[..]));
        assert_eq!(backup_kept.as_deref(), Some(&b"older original"[..]));
    }

    #[test]
    fn copy_args_seek_before_input() {
        let args = copy_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &media(Some(30.0), Some("yuv420p")),
            Some(&trim(0.0, 3.0)),
            true,
        );
        // A cut from 0 doesn't seek at all.
        assert!(!args.iter().any(|a| a == "-ss"));
        assert!(pos(&args, "-t") > pos(&args, "-i"));
        assert_eq!(arg_after(&args, "-c"), Some("copy"));
        assert!(args.iter().any(|a| a == "-an"));

        let args = copy_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &media(Some(30.0), Some("yuv420p")),
            Some(&trim(1.5, 3.0)),
            true,
        );
        assert_eq!(arg_after(&args, "-ss"), Some("1.500"));
        assert!(pos(&args, "-ss") < pos(&args, "-i"));
    }

    #[test]
    fn cuts_from_zero_skip_the_seek() {
        let settings = CompressionSettings::default_target();
        let from_zero = trim(0.0, 2.0);
        let encode = encode_args(
            Path::new("in.avi"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 128_000),
            Some(&from_zero),
            1,
            Some(30.0),
        );
        assert!(!encode.iter().any(|a| a == "-ss"));
        assert_eq!(arg_after(&encode, "-t"), Some("2.000"));
        let exact = exact_edit_args(
            Path::new("in.avi"),
            Path::new("out.mp4"),
            3_000_000,
            Some(&from_zero),
            false,
            Some(30.0),
            &[128_000],
        );
        assert!(!exact.iter().any(|a| a == "-ss"));
        assert_eq!(arg_after(&exact, "-t"), Some("2.000"));
    }

    #[test]
    fn exact_args_reencode_yuv420p() {
        let args = exact_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            3_000_000,
            Some(&trim(2.0, 4.0)),
            false,
            Some(30.0),
            &[128_000],
        );
        assert!(pos(&args, "-ss") < pos(&args, "-i"));
        assert_eq!(arg_after(&args, "-pix_fmt"), Some("yuv420p"));
        assert_eq!(arg_after(&args, "-b:v"), Some("3000000"));
        assert_eq!(arg_after(&args, "-c:a"), Some("aac"));
    }

    #[test]
    fn copy_must_match_requested_length() {
        assert!(duration_matches(2.0, 2.1));
        assert!(!duration_matches(2.0, 4.0));
        assert!(!duration_matches(2.0, 3.2));
    }

    #[test]
    fn source_bitrate_stays_near_the_file() {
        // 4 seconds, 4_000_000 bytes → 8 Mbps. Mute keeps that for video.
        let muted = source_video_bitrate_bps(4_000_000, 4.0, 0);
        assert!((muted as i64 - 8_000_000).abs() < 2);
        let with_audio = source_video_bitrate_bps(4_000_000, 4.0, 96_000);
        assert!((with_audio as i64 - 7_904_000).abs() < 2);
    }

    #[test]
    fn exact_audio_follows_the_source_rate() {
        let mut m = media(Some(30.0), Some("yuv420p"));
        m.audio_bitrates_bps = vec![Some(96_000)];
        assert_eq!(exact_audio_bitrates(&m), [96_000]);
        // Capped, floored, and a guess where ffprobe had nothing.
        m.audio_track_count = 4;
        m.audio_bitrates_bps = vec![Some(320_000), Some(24_000), None];
        assert_eq!(exact_audio_bitrates(&m), [160_000, 64_000, 128_000, 128_000]);
        m.audio_track_count = 0;
        m.audio_bitrates_bps.clear();
        assert!(exact_audio_bitrates(&m).is_empty());
    }

    #[test]
    fn exact_args_audio_rate_per_track() {
        let args = exact_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            3_000_000,
            Some(&trim(2.0, 4.0)),
            false,
            Some(30.0),
            &[96_000, 160_000],
        );
        assert_eq!(arg_after(&args, "-c:a"), Some("aac"));
        assert_eq!(arg_after(&args, "-b:a:0"), Some("96000"));
        assert_eq!(arg_after(&args, "-b:a:1"), Some("160000"));
        assert!(!args.iter().any(|a| a == "-b:a"));
    }

    #[test]
    fn source_audio_is_what_the_file_spends() {
        let mut m = media(Some(30.0), Some("yuv420p"));
        m.audio_bitrates_bps = vec![Some(320_000)];
        // Not capped: this is what comes off the file's average.
        assert_eq!(source_audio_bps(&m), 320_000);
        m.audio_bitrates_bps = vec![None];
        assert_eq!(source_audio_bps(&m), 128_000);
    }

    #[test]
    fn exact_cut_sizes_video_like_the_squeeze_cap() {
        // Probed rate wins over the file average (10 MB over 10 s, 8 Mbps).
        let mut m = media(Some(30.0), Some("yuv420p"));
        m.video_bitrate_bps = Some(5_000_000);
        assert_eq!(exact_video_bitrate_bps(&m, 128_000), 5_000_000);
        // HEVC gets the same 1.5x as the squeeze path.
        m.video_codec = Some("hevc".to_string());
        assert_eq!(exact_video_bitrate_bps(&m, 128_000), 7_500_000);
        let args = exact_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            exact_video_bitrate_bps(&m, 128_000),
            None,
            false,
            Some(30.0),
            &[128_000],
        );
        assert_eq!(arg_after(&args, "-b:v"), Some("7500000"));
        // Without a probed rate, fall back to the file estimate.
        m.video_bitrate_bps = None;
        m.video_codec = Some("h264".to_string());
        assert_eq!(
            exact_video_bitrate_bps(&m, 128_000),
            source_video_bitrate_bps(m.size_bytes, m.duration_seconds, 128_000)
        );
    }

    #[test]
    fn reencodes_keep_source_frame_timing() {
        let settings = CompressionSettings::default_target();
        let squeeze = encode_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &settings,
            &plan(2_000_000, 128_000),
            None,
            1,
            Some(30.0),
        );
        assert_eq!(arg_after(&squeeze, "-fps_mode"), Some("passthrough"));
        let exact = exact_edit_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            3_000_000,
            None,
            true,
            Some(30.0),
            &[],
        );
        assert_eq!(arg_after(&exact, "-fps_mode"), Some("passthrough"));
    }

    #[test]
    fn replace_blockers_are_known_before_encoding() {
        let dir = std::env::temp_dir().join(format!("squeeze-blocker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mov = dir.join("clip.mov");
        std::fs::write(&mov, b"source").unwrap();

        let free = check_replace_possible(&mov, OutputMode::Replace, None).is_ok();
        // Replacing clip.mov writes clip.mp4, so an existing one is in the way.
        std::fs::write(dir.join("clip.mp4"), b"someone else's").unwrap();
        let taken = check_replace_possible(&mov, OutputMode::Replace, None);
        let copy_beside_ok = check_replace_possible(&mov, OutputMode::CopyBeside, None).is_ok();
        std::fs::write(backup_path(&mov), b"older original").unwrap();
        let leftover = check_replace_possible(&mov, OutputMode::Replace, None);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(free);
        assert!(matches!(taken, Err(AppError::OutputAlreadyExists(_))), "{taken:?}");
        assert!(copy_beside_ok);
        assert!(matches!(leftover, Err(AppError::LeftoverBackup(_))), "{leftover:?}");
    }

    #[test]
    fn names_streams_the_build_cannot_decode() {
        let audio = "[aist#0:1/pcm_s24be @ 000001b742a33000] Decoding requested, but no decoder found for: pcm_s24be";
        assert_eq!(
            undecodable_stream(audio).as_deref(),
            Some("Squeeze can't decode this file's audio (pcm_s24be). Turn on Mute audio to keep just the video.")
        );
        let av1 = "[vist#0:0/av1 @ 00000228c7a471c0] [dec:av1 @ 00000228c628ad40] Error submitting packet to decoder: Function not implemented";
        assert_eq!(
            undecodable_stream(av1).as_deref(),
            Some("Squeeze can't decode this file's video (av1).")
        );
        assert_eq!(undecodable_stream("[out#0/mp4 @ 0] Conversion failed!"), None);
        assert_eq!(
            undecodable_stream("[vist#0:0/h264 @ 0] [dec:h264 @ 0] Error submitting packet to decoder: Invalid data found when processing input"),
            None
        );
    }

    #[test]
    fn trims_copy_only_codecs_that_play_in_mp4() {
        let h264_mp4 = media(Some(30.0), Some("yuv420p"));
        assert!(video_copies_into_mp4(&h264_mp4));
        for codec in ["vp8", "vp9", "av1", "mpeg4", "mjpeg", "wmv2", "flv1", "prores"] {
            let mut m = h264_mp4.clone();
            m.video_codec = Some(codec.to_string());
            assert!(!video_copies_into_mp4(&m), "{codec}");
        }
        let mut mkv_hevc = h264_mp4.clone();
        mkv_hevc.video_codec = Some("hevc".to_string());
        mkv_hevc.container = Some("matroska,webm".to_string());
        assert!(video_copies_into_mp4(&mkv_hevc));
        let mut avi = h264_mp4.clone();
        avi.container = Some("avi".to_string());
        assert!(!video_copies_into_mp4(&avi));
        let mut unknown = h264_mp4.clone();
        unknown.container = None;
        assert!(!video_copies_into_mp4(&unknown));
    }

    #[test]
    fn copy_args_reencode_audio_mp4_players_skip() {
        let mut m = media(Some(30.0), Some("yuv420p"));
        let cut = trim(0.0, 2.0);
        let args = copy_edit_args(Path::new("in.mov"), Path::new("out.mp4"), &m, Some(&cut), false);
        assert!(!args.iter().any(|a| a == "-c:a"));

        for codec in ["pcm_s16le", "alac", "flac", "opus", "vorbis", "ac3"] {
            m.audio_codecs = vec!["aac".to_string(), codec.to_string()];
            let args =
                copy_edit_args(Path::new("in.mov"), Path::new("out.mp4"), &m, Some(&cut), false);
            assert_eq!(arg_after(&args, "-c"), Some("copy"), "{codec}");
            assert_eq!(arg_after(&args, "-c:a"), Some("aac"), "{codec}");
            assert!(pos(&args, "-c:a") > pos(&args, "-c"));
        }
        // Muted: nothing to re-encode.
        let args = copy_edit_args(Path::new("in.mov"), Path::new("out.mp4"), &m, Some(&cut), true);
        assert!(!args.iter().any(|a| a == "-c:a"));
    }

    #[test]
    fn copied_hevc_is_tagged_hvc1() {
        let mut m = media(Some(30.0), Some("yuv420p"));
        let args = copy_edit_args(Path::new("in.mp4"), Path::new("out.mp4"), &m, None, true);
        assert!(!args.iter().any(|a| a == "-tag:v"));
        m.video_codec = Some("hevc".to_string());
        let args = copy_edit_args(Path::new("in.mkv"), Path::new("out.mp4"), &m, None, true);
        assert_eq!(arg_after(&args, "-tag:v"), Some("hvc1"));
    }
}
