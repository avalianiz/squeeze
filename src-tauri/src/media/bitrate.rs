use std::cmp::Ordering;

use crate::error::AppError;
use crate::media::ffmpeg::DEFAULT_FPS_CAP;
use crate::models::{CompressionSettings, PlanPreview};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitratePlan {
    pub video_bitrate_bps: u32,
    pub audio_bitrate_bps: u32,
}

/// What is known about the source when planning. Fields are optional so the
/// preview still works before a probe.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceInfo<'a> {
    pub video_bitrate_bps: Option<u64>,
    /// None when unknown; audio is then budgeted as usual.
    pub has_audio: Option<bool>,
    /// ffprobe codec name of the source video, such as h264 or hevc.
    pub video_codec: Option<&'a str>,
}

/// How much more bitrate H.264 needs to match the source codec's quality.
/// HEVC, AV1 and VP9 get about the same picture from two thirds the bits.
pub fn h264_bitrate_factor(codec: Option<&str>) -> f64 {
    match codec {
        Some(name)
            if ["hevc", "av1", "vp9"]
                .iter()
                .any(|efficient| name.eq_ignore_ascii_case(efficient)) =>
        {
            1.5
        }
        _ => 1.0,
    }
}

/// The source's video bitrate expressed as an H.264 bitrate of similar quality.
pub fn h264_equivalent_bps(source_bps: u64, codec: Option<&str>) -> u64 {
    (source_bps as f64 * h264_bitrate_factor(codec)).round() as u64
}

/// A source with no audio track needs no audio budget.
fn settings_for_source(settings: &CompressionSettings, source: SourceInfo) -> CompressionSettings {
    let mut settings = settings.clone();
    if source.has_audio == Some(false) {
        settings.mute_audio = true;
        settings.audio_bitrate_kbps = 0;
    }
    settings
}

const ABSOLUTE_MIN_VIDEO_BPS: u32 = 50_000;
/// MP4 index and muxing cost. Invisible on short clips, but on long low-bitrate
/// ones it is enough to push the file past the target.
const CONTAINER_OVERHEAD_BPS: u32 = 16_000;
const MIN_RETRY_VIDEO_BPS: u32 = 30_000;

pub fn plan_bitrates(
    duration_seconds: f64,
    settings: &CompressionSettings,
) -> Result<BitratePlan, AppError> {
    if duration_seconds <= 0.0 {
        return Err(AppError::InvalidVideo("duration must be > 0".to_string()));
    }

    let audio_bitrate_bps = settings.effective_audio_bitrate_kbps().saturating_mul(1000);
    let usable_bytes = (settings.target_size_bytes as f64) * 0.97;
    let total_bits = usable_bytes * 8.0;
    let total_bitrate = total_bits / duration_seconds - CONTAINER_OVERHEAD_BPS as f64;

    if total_bitrate <= audio_bitrate_bps as f64 {
        return Err(AppError::TargetBitrateTooLow);
    }

    let video_bitrate = (total_bitrate - audio_bitrate_bps as f64).floor() as u32;
    if video_bitrate < ABSOLUTE_MIN_VIDEO_BPS {
        return Err(AppError::TargetBitrateTooLow);
    }

    Ok(BitratePlan {
        video_bitrate_bps: video_bitrate,
        audio_bitrate_bps,
    })
}

/// The target-size plan, with video capped at the source's average bitrate
/// (scaled up for sources in a more efficient codec than H.264).
/// Re-encoding above the source's rate only makes the file bigger: a short
/// trim with a roomy target used to come out several times the size of that
/// part of the source.
pub fn plan_for_source(
    duration_seconds: f64,
    settings: &CompressionSettings,
    source: SourceInfo,
) -> Result<BitratePlan, AppError> {
    let plan = plan_bitrates(duration_seconds, &settings_for_source(settings, source))?;
    Ok(cap_to_source(plan, source))
}

fn cap_to_source(plan: BitratePlan, source: SourceInfo) -> BitratePlan {
    let Some(source_bps) = source.video_bitrate_bps else {
        return plan;
    };
    let cap = h264_equivalent_bps(source_bps, source.video_codec)
        .max(ABSOLUTE_MIN_VIDEO_BPS as u64)
        .min(u32::MAX as u64) as u32;
    BitratePlan {
        video_bitrate_bps: plan.video_bitrate_bps.min(cap),
        ..plan
    }
}

fn estimated_bytes(plan: &BitratePlan, duration_seconds: f64) -> u64 {
    let bps = plan.video_bitrate_bps as f64
        + plan.audio_bitrate_bps as f64
        + CONTAINER_OVERHEAD_BPS as f64;
    (bps * duration_seconds / 8.0).round() as u64
}

/// Splits the audio budget so extra tracks don't push the file past the target.
/// The first track gets half, since it's the one most players use.
pub fn audio_track_bitrates(total_bps: u32, tracks: usize) -> Vec<u32> {
    if tracks <= 1 {
        return vec![total_bps; tracks];
    }
    let first = total_bps / 2;
    let rest = (total_bps - first) / (tracks - 1) as u32;
    let mut rates = vec![rest; tracks];
    rates[0] = first;
    rates
}

/// Second-attempt plan, lowered by how far the first attempt overshot.
pub fn retry_plan(
    plan: &BitratePlan,
    actual_bytes: u64,
    target_bytes: u64,
    duration_seconds: f64,
) -> BitratePlan {
    let excess_bytes = actual_bytes as f64 - target_bytes as f64 * 0.97;
    let excess_bps = excess_bytes * 8.0 / duration_seconds;
    let video = plan.video_bitrate_bps as f64;
    let lowered = (video - excess_bps)
        .min(video * 0.85)
        .max(MIN_RETRY_VIDEO_BPS as f64);
    BitratePlan {
        video_bitrate_bps: lowered.floor() as u32,
        audio_bitrate_bps: plan.audio_bitrate_bps,
    }
}

fn quality_floor_bps(max_height: Option<u32>) -> u32 {
    match max_height {
        Some(h) if h <= 720 => 400_000,
        Some(h) if h <= 1080 => 800_000,
        _ => 1_200_000,
    }
}

fn format_mbps(bps: u32) -> String {
    let mbps = bps as f64 / 1_000_000.0;
    if mbps >= 10.0 {
        format!("{:.0} Mbps", mbps)
    } else if mbps >= 1.0 {
        format!("{:.1} Mbps", mbps)
    } else {
        format!("{:.0} kbps", bps as f64 / 1000.0)
    }
}

fn format_duration_short(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    if total >= 3600 {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        format!("{h}h {m}m {s}s")
    } else if total >= 60 {
        let m = total / 60;
        let s = total % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else {
        format!("{total}s")
    }
}

fn format_target_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if (mb - mb.round()).abs() < 0.05 {
        format!("{:.0} MB", mb.round())
    } else {
        format!("{mb:.1} MB")
    }
}

fn min_target_bytes_for(duration_seconds: f64, audio_kbps: u32) -> u64 {
    let audio_bps = audio_kbps.saturating_mul(1000) as f64;
    let needed_bps = ABSOLUTE_MIN_VIDEO_BPS as f64 + CONTAINER_OVERHEAD_BPS as f64 + audio_bps + 1.0;
    let bytes = (needed_bps * duration_seconds / 8.0) / 0.97;
    bytes.ceil() as u64
}

struct FitCandidate {
    label: &'static str,
    max_width: Option<u32>,
    max_height: Option<u32>,
    max_fps: Option<u32>,
}

const FIT_LADDER: &[FitCandidate] = &[
    FitCandidate {
        label: "1080p",
        max_width: Some(1920),
        max_height: Some(1080),
        max_fps: None,
    },
    FitCandidate {
        label: "1080p at 30 fps",
        max_width: Some(1920),
        max_height: Some(1080),
        max_fps: Some(30),
    },
    FitCandidate {
        label: "720p",
        max_width: Some(1280),
        max_height: Some(720),
        max_fps: None,
    },
    FitCandidate {
        label: "720p at 30 fps",
        max_width: Some(1280),
        max_height: Some(720),
        max_fps: Some(30),
    },
];

/// Frame rate a setting actually encodes at: "Full" (None) still caps at 60.
fn effective_max_fps(max_fps: Option<u32>) -> u32 {
    max_fps.unwrap_or(DEFAULT_FPS_CAP).min(DEFAULT_FPS_CAP)
}

/// True when the fit lowers resolution or frame rate and raises neither, so
/// suggesting it always changes the output.
fn fit_tightens(settings: &CompressionSettings, fit: &FitCandidate) -> bool {
    let height_cmp = match (settings.max_height, fit.max_height) {
        (None, Some(_)) => Ordering::Less,
        (Some(cur), Some(next)) => next.cmp(&cur),
        (Some(_), None) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    let fps_cmp = effective_max_fps(fit.max_fps).cmp(&effective_max_fps(settings.max_fps));
    height_cmp != Ordering::Greater
        && fps_cmp != Ordering::Greater
        && (height_cmp == Ordering::Less || fps_cmp == Ordering::Less)
}

fn suggest_fit_for_bitrate(video_bps: u32, settings: &CompressionSettings) -> Option<&'static FitCandidate> {
    let current_floor = quality_floor_bps(settings.max_height);
    if video_bps >= current_floor {
        return None;
    }

    FIT_LADDER
        .iter()
        .find(|fit| fit_tightens(settings, fit) && video_bps >= quality_floor_bps(fit.max_height))
}

pub fn preview_plan(
    duration_seconds: f64,
    settings: &CompressionSettings,
    source: SourceInfo,
) -> PlanPreview {
    let settings = &settings_for_source(settings, source);
    let audio_bitrate_bps = settings.effective_audio_bitrate_kbps().saturating_mul(1000);
    let duration_label = format_duration_short(duration_seconds);
    let target_label = format_target_mb(settings.target_size_bytes);

    match plan_bitrates(duration_seconds, settings) {
        Ok(target_plan) => {
            let plan = cap_to_source(target_plan, source);
            // Capped at the source, the file comes out under the target.
            let size_label = if plan.video_bitrate_bps < target_plan.video_bitrate_bps {
                format_target_mb(estimated_bytes(&plan, duration_seconds))
            } else {
                target_label.clone()
            };

            let mut suggested_fit_label = None;
            let mut suggested_max_width = None;
            let mut suggested_max_height = None;
            let mut suggested_max_fps = None;

            // Judge quality on the target's bitrate: a low-bitrate source is
            // not a reason to drop resolution.
            if let Some(fit) = suggest_fit_for_bitrate(target_plan.video_bitrate_bps, settings) {
                suggested_fit_label = Some(fit.label.to_string());
                suggested_max_width = fit.max_width;
                suggested_max_height = fit.max_height;
                suggested_max_fps = fit.max_fps;
            }

            let message = if let Some(ref label) = suggested_fit_label {
                format!(
                    "{duration_label} · about {} video · about {size_label}. Low for this resolution; try {label}.",
                    format_mbps(plan.video_bitrate_bps)
                )
            } else {
                format!(
                    "{duration_label} · about {} video · about {size_label}",
                    format_mbps(plan.video_bitrate_bps)
                )
            };

            PlanPreview {
                ok: true,
                duration_seconds,
                target_size_bytes: settings.target_size_bytes,
                video_bitrate_bps: Some(plan.video_bitrate_bps),
                audio_bitrate_bps: plan.audio_bitrate_bps,
                message,
                squeeze_blocked: false,
                suggested_fit_label,
                suggested_max_width,
                suggested_max_height,
                suggested_max_fps,
                suggested_mute: false,
                suggested_target_mb: None,
            }
        }
        Err(_) => {
            let mut suggested_mute = false;
            let mut suggested_target_mb = None;
            let message;

            if !settings.mute_audio {
                let mut muted = settings.clone();
                muted.mute_audio = true;
                muted.audio_bitrate_kbps = 0;
                if plan_bitrates(duration_seconds, &muted).is_ok() {
                    suggested_mute = true;
                    message = format!(
                        "{duration_label} is too long for {target_label} with audio. Mute audio or raise the target."
                    );
                } else {
                    let min_bytes =
                        min_target_bytes_for(duration_seconds, 0);
                    let min_mb = ((min_bytes as f64) / (1024.0 * 1024.0)).ceil() as u32;
                    suggested_target_mb = Some(min_mb.max(1));
                    message = format!(
                        "{duration_label} is too long for {target_label}. Try about {min_mb} MB, a shorter trim, or mute audio."
                    );
                }
            } else {
                let min_bytes = min_target_bytes_for(duration_seconds, 0);
                let min_mb = ((min_bytes as f64) / (1024.0 * 1024.0)).ceil() as u32;
                suggested_target_mb = Some(min_mb.max(1));
                message = format!(
                    "{duration_label} is too long for {target_label}. Try about {min_mb} MB or a shorter trim."
                );
            }

            // Even when blocked, suggest a tighter fit so the levers below are obvious.
            let mut suggested_fit_label = None;
            let mut suggested_max_width = None;
            let mut suggested_max_height = None;
            let mut suggested_max_fps = None;
            if let Some(fit) = FIT_LADDER.last() {
                if fit_tightens(settings, fit) {
                    suggested_fit_label = Some(fit.label.to_string());
                    suggested_max_width = fit.max_width;
                    suggested_max_height = fit.max_height;
                    suggested_max_fps = fit.max_fps;
                }
            }

            PlanPreview {
                ok: false,
                duration_seconds,
                target_size_bytes: settings.target_size_bytes,
                video_bitrate_bps: None,
                audio_bitrate_bps,
                message,
                squeeze_blocked: true,
                suggested_fit_label,
                suggested_max_width,
                suggested_max_height,
                suggested_max_fps,
                suggested_mute,
                suggested_target_mb,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_clip_gets_usable_video_bitrate() {
        let settings = CompressionSettings::default_target();
        let plan = plan_bitrates(60.0, &settings).expect("plan");
        assert!(plan.video_bitrate_bps > 1_000_000);
        assert!(plan.video_bitrate_bps < 3_500_000);
        assert_eq!(plan.audio_bitrate_bps, 128_000);
    }

    #[test]
    fn long_clip_bitrate_too_low() {
        let settings = CompressionSettings::default_target();
        assert!(matches!(
            plan_bitrates(60.0 * 60.0 * 3.0, &settings),
            Err(AppError::TargetBitrateTooLow)
        ));
    }

    #[test]
    fn retry_drops_by_the_overshoot() {
        let plan = BitratePlan {
            video_bitrate_bps: 1_000_000,
            audio_bitrate_bps: 128_000,
        };
        // Barely over: the usual 15% cut.
        let small = retry_plan(&plan, 10_010_000, 10_000_000, 60.0);
        assert_eq!(small.video_bitrate_bps, 850_000);
        // 3.3 MB over the safe size in 60s needs 440 kbps off.
        let large = retry_plan(&plan, 13_000_000, 10_000_000, 60.0);
        assert_eq!(large.video_bitrate_bps, 560_000);
        // Never below the floor.
        let huge = retry_plan(&plan, 90_000_000, 10_000_000, 60.0);
        assert_eq!(huge.video_bitrate_bps, MIN_RETRY_VIDEO_BPS);
    }

    #[test]
    fn audio_tracks_share_one_budget() {
        assert!(audio_track_bitrates(128_000, 0).is_empty());
        assert_eq!(audio_track_bitrates(128_000, 1), [128_000]);
        assert_eq!(audio_track_bitrates(128_000, 2), [64_000, 64_000]);
        assert_eq!(audio_track_bitrates(128_000, 3), [64_000, 32_000, 32_000]);
        assert!(audio_track_bitrates(128_000, 6).iter().sum::<u32>() <= 128_000);
    }

    #[test]
    fn mute_frees_audio_budget() {
        let mut settings = CompressionSettings::default_target();
        settings.mute_audio = true;
        settings.audio_bitrate_kbps = 0;
        let plan = plan_bitrates(60.0, &settings).expect("plan");
        assert_eq!(plan.audio_bitrate_bps, 0);
        assert!(plan.video_bitrate_bps > 2_500_000);
    }

    #[test]
    fn preview_blocks_long_clip() {
        let settings = CompressionSettings::default_target();
        let preview = preview_plan(60.0 * 60.0 * 3.0, &settings, SourceInfo::default());
        assert!(!preview.ok);
        assert!(preview.squeeze_blocked);
        assert!(preview.suggested_mute || preview.suggested_target_mb.is_some());
    }

    #[test]
    fn short_trim_never_exceeds_source_bitrate() {
        // 3 s out of a 10 MB target would allow ~25 Mbps; the source has 6.
        let settings = CompressionSettings::with_target_bytes(10 * 1024 * 1024);
        let source = SourceInfo {
            video_bitrate_bps: Some(6_000_000),
            has_audio: None,
            video_codec: None,
        };
        let plan = plan_for_source(3.0, &settings, source).expect("plan");
        assert_eq!(plan.video_bitrate_bps, 6_000_000);
        // A long clip is limited by the target as before.
        let long = plan_for_source(60.0, &settings, source).expect("plan");
        assert!(long.video_bitrate_bps < 6_000_000);
        assert_eq!(long, plan_bitrates(60.0, &settings).expect("plan"));
    }

    #[test]
    fn preview_matches_the_capped_plan() {
        let settings = CompressionSettings::with_target_bytes(10 * 1024 * 1024);
        let source = SourceInfo {
            video_bitrate_bps: Some(1_000_000),
            has_audio: None,
            video_codec: None,
        };
        let preview = preview_plan(3.0, &settings, source);
        let plan = plan_for_source(3.0, &settings, source).expect("plan");
        assert_eq!(preview.video_bitrate_bps, Some(plan.video_bitrate_bps));
        assert!(preview.message.contains("1.0 Mbps"));
        assert!(!preview.message.contains("10 MB"));
        // A low-bitrate source does not trigger a lower resolution hint.
        assert!(preview.suggested_fit_label.is_none());
    }

    #[test]
    fn no_audio_track_means_no_audio_budget() {
        let settings = CompressionSettings::default_target();
        let silent = SourceInfo {
            video_bitrate_bps: None,
            has_audio: Some(false),
            video_codec: None,
        };
        let with_audio = plan_for_source(60.0, &settings, SourceInfo::default()).expect("plan");
        let without = plan_for_source(60.0, &settings, silent).expect("plan");
        assert_eq!(with_audio.audio_bitrate_bps, 128_000);
        assert_eq!(without.audio_bitrate_bps, 0);
        assert_eq!(
            without.video_bitrate_bps,
            with_audio.video_bitrate_bps + 128_000
        );
        let preview = preview_plan(60.0, &settings, silent);
        assert_eq!(preview.audio_bitrate_bps, 0);
        assert_eq!(preview.video_bitrate_bps, Some(without.video_bitrate_bps));
    }

    #[test]
    fn preview_ok_for_short_clip() {
        let settings = CompressionSettings::default_target();
        let preview = preview_plan(14.0, &settings, SourceInfo::default());
        assert!(preview.ok);
        assert!(!preview.squeeze_blocked);
        assert!(preview.message.contains("14s"));
        assert!(preview.message.contains("MB"));
        assert!(!preview.message.contains('\u{2014}'));
        assert!(!preview.message.contains('\u{2192}'));
    }

    fn at_fit(max_height: Option<u32>, max_fps: Option<u32>) -> CompressionSettings {
        let mut settings = CompressionSettings::default_target();
        settings.max_width = max_height.map(|h| h * 16 / 9);
        settings.max_height = max_height;
        settings.max_fps = max_fps;
        settings
    }

    #[test]
    fn fit_suggestion_always_changes_something() {
        let fit = suggest_fit_for_bitrate(1_000_000, &at_fit(None, None)).expect("fit");
        assert_eq!(fit.label, "1080p");
        // "Full" already stops at 60, so "720p" keeps the frame rate as is.
        let fit = suggest_fit_for_bitrate(700_000, &at_fit(Some(1080), None)).expect("fit");
        assert_eq!(fit.label, "720p");
        let fit = suggest_fit_for_bitrate(700_000, &at_fit(Some(1080), Some(60))).expect("fit");
        assert_eq!(fit.label, "720p");
        // Plain "720p" would raise 30 fps back to 60.
        let fit = suggest_fit_for_bitrate(500_000, &at_fit(Some(1080), Some(30))).expect("fit");
        assert_eq!(fit.label, "720p at 30 fps");
        assert!(suggest_fit_for_bitrate(300_000, &at_fit(Some(720), Some(30))).is_none());
        // No step is a no-op now that "Full" means up to 60.
        for fit in FIT_LADDER {
            assert_ne!(fit.max_fps, Some(DEFAULT_FPS_CAP), "{}", fit.label);
        }
        let same = at_fit(Some(1080), Some(60));
        assert!(!fit_tightens(&same, &FIT_LADDER[0]));
    }

    #[test]
    fn blocked_preview_suggests_only_a_real_change() {
        let long = 60.0 * 60.0 * 3.0;
        let preview = preview_plan(long, &at_fit(Some(1080), None), SourceInfo::default());
        assert!(preview.squeeze_blocked);
        assert_eq!(preview.suggested_fit_label.as_deref(), Some("720p at 30 fps"));
        let preview = preview_plan(long, &at_fit(Some(720), Some(30)), SourceInfo::default());
        assert!(preview.squeeze_blocked);
        assert!(preview.suggested_fit_label.is_none());
    }

    #[test]
    fn efficient_source_codecs_get_more_h264_bitrate() {
        assert_eq!(h264_bitrate_factor(Some("hevc")), 1.5);
        assert_eq!(h264_bitrate_factor(Some("AV1")), 1.5);
        assert_eq!(h264_bitrate_factor(Some("vp9")), 1.5);
        assert_eq!(h264_bitrate_factor(Some("h264")), 1.0);
        assert_eq!(h264_bitrate_factor(Some("mpeg4")), 1.0);
        assert_eq!(h264_bitrate_factor(None), 1.0);

        let settings = CompressionSettings::with_target_bytes(10 * 1024 * 1024);
        let hevc = SourceInfo {
            video_bitrate_bps: Some(4_000_000),
            has_audio: None,
            video_codec: Some("hevc"),
        };
        let h264 = SourceInfo {
            video_codec: Some("h264"),
            ..hevc
        };
        assert_eq!(plan_for_source(3.0, &settings, hevc).expect("plan").video_bitrate_bps, 6_000_000);
        assert_eq!(plan_for_source(3.0, &settings, h264).expect("plan").video_bitrate_bps, 4_000_000);
        // Still never above what the target allows.
        let long = plan_for_source(60.0, &settings, hevc).expect("plan");
        assert_eq!(long, plan_bitrates(60.0, &settings).expect("plan"));
        // The preview shows the same number.
        let preview = preview_plan(3.0, &settings, hevc);
        assert_eq!(preview.video_bitrate_bps, Some(6_000_000));
    }
}
