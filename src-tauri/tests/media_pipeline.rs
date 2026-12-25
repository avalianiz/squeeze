//! End-to-end checks of the encode pipeline.
//!
//! Clips are generated with a system ffmpeg (the bundled one has no lavfi or
//! libx265) and processed with the BUNDLED ffmpeg, the one users run. Every
//! test skips with a message when either is unavailable, so CI's empty
//! placeholder sidecars don't break anything.
//!
//! Set SQUEEZE_TEST_FFMPEG to pick a system ffmpeg other than the one on PATH.
//! Set SQUEEZE_REQUIRE_MEDIA_TESTS=1 to make every skip a failure instead, as
//! the CI job that has real sidecars does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use squeeze_lib::media::{binaries, ffmpeg, ffprobe};
use squeeze_lib::models::{
    CompressResult, CompressionSettings, JobKind, Media, OutputMode, TrimRange,
};

const MB: u64 = 1024 * 1024;

struct Env {
    system_ffmpeg: PathBuf,
    dir: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn runs(cmd: &mut Command) -> bool {
    cmd.output().map(|o| o.status.success()).unwrap_or(false)
}

fn has_lavfi(ffmpeg: &Path) -> bool {
    runs(Command::new(ffmpeg).args([
        "-hide_banner", "-v", "error", "-f", "lavfi", "-i", "nullsrc=d=0.1", "-f", "null", "-",
    ]))
}

/// The first ffmpeg on PATH that has lavfi. Searched by hand because cargo
/// puts target/debug on PATH for tests, and Tauri copies the stripped bundled
/// ffmpeg there, so a plain Command::new("ffmpeg") would find that one.
fn find_system_ffmpeg() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SQUEEZE_TEST_FFMPEG") {
        let path = PathBuf::from(path);
        return has_lavfi(&path).then_some(path);
    }
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .find(|candidate| has_lavfi(candidate))
}

/// Prints why a test is skipped, or fails it when SQUEEZE_REQUIRE_MEDIA_TESTS
/// says the media tests must run.
fn skip(message: &str) {
    let required = std::env::var("SQUEEZE_REQUIRE_MEDIA_TESTS")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false);
    if required {
        panic!("SQUEEZE_REQUIRE_MEDIA_TESTS is set, so not {message}");
    }
    eprintln!("{message}");
}

/// None (after printing why) when the test can't run here.
fn setup(test: &str) -> Option<Env> {
    let bundled_ok = ["ffmpeg", "ffprobe"].iter().all(|tool| {
        binaries::find(tool)
            .filter(|p| std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false))
            .map(|p| runs(Command::new(p).arg("-version")))
            .unwrap_or(false)
    });
    if !bundled_ok {
        skip(&format!(
            "skipping {test}: bundled ffmpeg/ffprobe missing or a placeholder (run npm run setup:ffmpeg)"
        ));
        return None;
    }

    let Some(system_ffmpeg) = find_system_ffmpeg() else {
        skip(&format!(
            "skipping {test}: no system ffmpeg with lavfi found on PATH (install ffmpeg or set SQUEEZE_TEST_FFMPEG)"
        ));
        return None;
    };

    let dir = std::env::temp_dir().join(format!("squeeze-it-{test}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    Some(Env { system_ffmpeg, dir })
}

struct Clip<'a> {
    name: &'a str,
    width: u32,
    height: u32,
    fps: u32,
    seconds: f64,
    audio: bool,
    /// Extra output options, e.g. a codec or bitrate.
    video_opts: &'a [&'a str],
    /// Display rotation in degrees, applied by a second stream-copy pass.
    rotation: Option<i32>,
}

impl Default for Clip<'_> {
    fn default() -> Self {
        Self {
            name: "clip.mp4",
            width: 1280,
            height: 720,
            fps: 30,
            seconds: 3.0,
            audio: true,
            video_opts: &[],
            rotation: None,
        }
    }
}

impl Env {
    fn system(&self, args: &[String]) -> bool {
        let out = Command::new(&self.system_ffmpeg)
            .args(["-hide_banner", "-v", "error", "-y"])
            .args(args)
            .output()
            .expect("run system ffmpeg");
        if !out.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        }
        out.status.success()
    }

    fn has_encoder(&self, name: &str) -> bool {
        Command::new(&self.system_ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(name))
            .unwrap_or(false)
    }

    fn make(&self, clip: Clip) -> PathBuf {
        let path = self.dir.join(clip.name);
        let raw = if clip.rotation.is_some() {
            self.dir.join(format!("unrotated-{}", clip.name))
        } else {
            path.clone()
        };
        let d = format!("{:.3}", clip.seconds);
        let mut args: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!("testsrc2=s={}x{}:r={}:d={d}", clip.width, clip.height, clip.fps),
        ];
        if clip.audio {
            args.extend(["-f".into(), "lavfi".into(), "-i".into(), format!("sine=f=440:d={d}")]);
        }
        if clip.video_opts.is_empty() {
            args.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p"].map(String::from));
        } else {
            args.extend(clip.video_opts.iter().map(|s| s.to_string()));
        }
        if clip.audio {
            args.extend(["-c:a", "aac", "-shortest"].map(String::from));
        }
        args.push(raw.display().to_string());
        assert!(self.system(&args), "couldn't generate {}", clip.name);

        if let Some(deg) = clip.rotation {
            let args: Vec<String> = vec![
                "-display_rotation".into(),
                deg.to_string(),
                "-i".into(),
                raw.display().to_string(),
                "-c".into(),
                "copy".into(),
                path.display().to_string(),
            ];
            assert!(self.system(&args), "couldn't rotate {}", clip.name);
        }
        path
    }

    /// PSNR in dB between frame `at` of `a` and the first frame of `b`.
    fn psnr_first_frame(&self, a: &Path, at: f64, b: &Path) -> f64 {
        let fa = self.dir.join(format!("frame-{at}.png"));
        let fb = self.dir.join("frame-out.png");
        assert!(self.system(&[
            "-i".into(),
            a.display().to_string(),
            "-ss".into(),
            format!("{at:.3}"),
            "-frames:v".into(),
            "1".into(),
            fa.display().to_string(),
        ]));
        assert!(self.system(&[
            "-i".into(),
            b.display().to_string(),
            "-frames:v".into(),
            "1".into(),
            fb.display().to_string(),
        ]));
        let out = Command::new(&self.system_ffmpeg)
            .args(["-hide_banner", "-i"])
            .arg(&fa)
            .arg("-i")
            .arg(&fb)
            .args(["-lavfi", "psnr", "-f", "null", "-"])
            .output()
            .expect("psnr");
        let log = String::from_utf8_lossy(&out.stderr);
        let avg = log
            .split("average:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("psnr output");
        if avg == "inf" {
            f64::INFINITY
        } else {
            avg.parse().expect("psnr number")
        }
    }
}

async fn run(
    path: &Path,
    settings: &CompressionSettings,
    kind: JobKind,
    mode: OutputMode,
    trim: Option<TrimRange>,
) -> CompressResult {
    ffmpeg::run_job(
        path,
        settings,
        mode,
        trim,
        None,
        kind,
        Arc::new(AtomicBool::new(false)),
        |_, _, _| {},
    )
    .await
    .unwrap_or_else(|e| panic!("job failed: {e}"))
}

async fn squeeze(path: &Path, settings: &CompressionSettings) -> (CompressResult, Media) {
    let result = run(path, settings, JobKind::Squeeze, OutputMode::CopyBeside, None).await;
    let media = probe(&result.output_path).await;
    (result, media)
}

async fn probe(path: impl AsRef<Path>) -> Media {
    ffprobe::probe(path.as_ref()).await.expect("probe output")
}

fn settings(target_mb: u64) -> CompressionSettings {
    CompressionSettings::with_target_bytes(target_mb * MB)
}

fn fps(media: &Media) -> f64 {
    media.frame_rate.expect("frame rate")
}

fn assert_duration(media: &Media, expected: f64) {
    assert!(
        (media.duration_seconds - expected).abs() <= 0.15,
        "duration {} != {expected}",
        media.duration_seconds
    );
}

#[tokio::test]
async fn caps_120_fps_at_60() {
    let Some(env) = setup("caps_120_fps_at_60") else { return };
    let src = env.make(Clip {
        fps: 120,
        ..Clip::default()
    });
    // Fits the target already; the frame rate alone makes it re-encode.
    let (result, out) = squeeze(&src, &settings(50)).await;
    assert!(!result.skipped);
    assert!((fps(&out) - 60.0).abs() < 0.5, "fps {}", fps(&out));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_eq!(out.audio_track_count, 1);
    assert_duration(&out, 3.0);
    assert!(result.output_size_bytes <= 50 * MB);
}

#[tokio::test]
async fn keeps_30_fps_under_a_60_cap() {
    let Some(env) = setup("keeps_30_fps_under_a_60_cap") else { return };
    let src = env.make(Clip {
        seconds: 4.0,
        video_opts: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "8M"],
        ..Clip::default()
    });
    for max_fps in [None, Some(60)] {
        let mut s = settings(1);
        s.max_fps = max_fps;
        let (result, out) = squeeze(&src, &s).await;
        assert!(!result.skipped);
        assert!((fps(&out) - 30.0).abs() < 0.5, "fps {} for {max_fps:?}", fps(&out));
        assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
        assert_duration(&out, 4.0);
        assert!(result.output_size_bytes <= MB);
        std::fs::remove_file(&result.output_path).expect("clean up");
    }
}

#[tokio::test]
async fn ten_bit_hevc_becomes_8bit_h264() {
    let Some(env) = setup("ten_bit_hevc_becomes_8bit_h264") else { return };
    if !env.has_encoder("libx265") {
        skip("skipping ten_bit_hevc_becomes_8bit_h264: system ffmpeg has no libx265");
        return;
    }
    let src = env.make(Clip {
        video_opts: &["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-x265-params", "log-level=error"],
        ..Clip::default()
    });
    assert_eq!(probe(&src).await.pix_fmt.as_deref(), Some("yuv420p10le"));

    let (result, out) = squeeze(&src, &settings(50)).await;
    assert!(!result.skipped, "10-bit under target must not be skipped");
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_duration(&out, 3.0);

    // A trim of a 10-bit source can't be a stream copy either.
    let mut mute = settings(50);
    mute.mute_audio = true;
    let trimmed = run(&src, &mute, JobKind::Trim, OutputMode::CopyBeside, None).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(t.pix_fmt.as_deref(), Some("yuv420p"));
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_track_count, 0);
}

#[tokio::test]
async fn portrait_720p_is_720x1280() {
    let Some(env) = setup("portrait_720p_is_720x1280") else { return };
    let src = env.make(Clip {
        width: 1080,
        height: 1920,
        ..Clip::default()
    });
    let mut s = settings(50);
    s.max_width = Some(1280);
    s.max_height = Some(720);
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped);
    assert_eq!((out.width, out.height), (Some(720), Some(1280)));
    assert_duration(&out, 3.0);
}

#[tokio::test]
async fn rotated_clip_scales_by_how_it_displays() {
    let Some(env) = setup("rotated_clip_scales_by_how_it_displays") else { return };
    // Stored 1920x1080, shown as 1080x1920 portrait.
    let src = env.make(Clip {
        width: 1920,
        height: 1080,
        rotation: Some(90),
        ..Clip::default()
    });
    let mut s = settings(50);
    s.max_width = Some(1280);
    s.max_height = Some(720);
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped);
    // ffmpeg rotates while decoding, so the output is upright portrait.
    assert_eq!((out.width, out.height), (Some(720), Some(1280)));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_duration(&out, 3.0);
}

#[tokio::test]
async fn mute_applies_to_files_under_target() {
    let Some(env) = setup("mute_applies_to_files_under_target") else { return };
    let src = env.make(Clip::default());
    let mut s = settings(50);
    s.mute_audio = true;
    s.audio_bitrate_kbps = 0;
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped, "mute must not be skipped");
    assert_eq!(out.audio_track_count, 0);
    assert_eq!(out.audio_codec, None);
    assert_duration(&out, 3.0);

    // And with nothing to change, a small file is still left alone.
    let (plain, _) = squeeze(&src, &settings(50)).await;
    assert!(plain.skipped);
}

#[tokio::test]
async fn no_audio_source_fits_the_target() {
    let Some(env) = setup("no_audio_source_fits_the_target") else { return };
    // 20 s into 1 MB is about 400 kbps, so a 128 kbps audio reserve would
    // be a third of the budget and easy to spot in the output size.
    let src = env.make(Clip {
        width: 640,
        height: 360,
        seconds: 20.0,
        audio: false,
        video_opts: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "4M"],
        ..Clip::default()
    });
    let (result, out) = squeeze(&src, &settings(1)).await;
    assert!(!result.skipped);
    assert_eq!(out.audio_track_count, 0);
    assert!(result.output_size_bytes <= MB, "{} bytes", result.output_size_bytes);
    assert!(
        result.output_size_bytes > MB * 85 / 100,
        "only {} bytes, budget probably still reserved for audio",
        result.output_size_bytes
    );
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_duration(&out, 20.0);
}

#[tokio::test]
async fn trim_from_the_middle() {
    let Some(env) = setup("trim_from_the_middle") else { return };
    // One keyframe every 10 s, so only a real decode can start at 4 s.
    let src = env.make(Clip {
        seconds: 10.0,
        video_opts: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "300", "-b:v", "2M"],
        ..Clip::default()
    });
    let source_bytes = std::fs::metadata(&src).expect("source").len();
    let range = TrimRange {
        start_seconds: 4.0,
        end_seconds: 7.0,
    };

    // Squeeze with a roomy target: must not inflate past the source's rate.
    let result = run(
        &src,
        &settings(10),
        JobKind::Squeeze,
        OutputMode::CopyBeside,
        Some(range.clone()),
    )
    .await;
    let out = probe(&result.output_path).await;
    assert_duration(&out, 3.0);
    assert_eq!(out.audio_track_count, 1);
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    let share = source_bytes as f64 * 3.0 / 10.0;
    assert!(
        (result.output_size_bytes as f64) < share * 1.5,
        "{} bytes for a 3 s slice of a {source_bytes} byte, 10 s file",
        result.output_size_bytes
    );
    // The first frame is the one at 4 s, not a keyframe before it.
    let here = env.psnr_first_frame(&src, 4.0, Path::new(&result.output_path));
    let off = env.psnr_first_frame(&src, 3.5, Path::new(&result.output_path));
    eprintln!("trim psnr: {here:.1} dB at 4 s, {off:.1} dB at 3.5 s");
    assert!(here > 25.0 && here > off + 3.0, "psnr at 4 s {here}, at 3.5 s {off}");

    // Trim job (exact cut) on the same span.
    let trimmed = run(&src, &settings(10), JobKind::Trim, OutputMode::CopyBeside, Some(range)).await;
    let t = probe(&trimmed.output_path).await;
    assert_duration(&t, 3.0);
    assert_eq!(t.audio_track_count, 1);
    assert_eq!(trimmed.note.as_deref(), Some("Exact cut (re-encoded)"));
}

#[tokio::test]
async fn restores_backup_left_by_a_crash() {
    let Some(env) = setup("restores_backup_left_by_a_crash") else { return };
    let src = env.make(Clip {
        fps: 120,
        ..Clip::default()
    });
    // A crash right after the original became the backup.
    let backup = env.dir.join("clip.squeeze-backup.mp4");
    std::fs::rename(&src, &backup).expect("fake crash");

    let result = run(&src, &settings(50), JobKind::Squeeze, OutputMode::Replace, None).await;
    assert!(!backup.exists(), "backup should be gone after a good replace");
    let out = probe(&result.output_path).await;
    assert_eq!(Path::new(&result.output_path), src.as_path());
    assert!((fps(&out) - 60.0).abs() < 0.5);
}

#[tokio::test]
async fn keeps_backup_when_the_final_file_is_broken() {
    let Some(env) = setup("keeps_backup_when_the_final_file_is_broken") else { return };
    let src = env.make(Clip::default());
    let backup = env.dir.join("clip.squeeze-backup.mp4");
    std::fs::copy(&src, &backup).expect("backup");
    // A half-written replacement at the original's path.
    std::fs::write(&src, b"not a video").expect("broken final");

    let err = ffmpeg::run_job(
        &src,
        &settings(50),
        OutputMode::Replace,
        None,
        None,
        JobKind::Squeeze,
        Arc::new(AtomicBool::new(false)),
        |_, _, _| {},
    )
    .await;
    assert!(err.is_err());
    assert!(backup.exists(), "backup must survive when the final file is invalid");
}

#[tokio::test]
async fn exact_cut_keeps_the_source_audio_rate() {
    let Some(env) = setup("exact_cut_keeps_the_source_audio_rate") else { return };
    // One keyframe every 10 s and a start after 0, so the trim re-encodes.
    let src = env.make(Clip {
        seconds: 10.0,
        video_opts: &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "300", "-b:v", "2M", "-b:a", "96k"],
        ..Clip::default()
    });
    let source_audio = probe(&src).await.audio_bitrates_bps[0].expect("source audio bitrate");
    assert!(source_audio < 110_000, "source audio {source_audio}");

    let range = TrimRange {
        start_seconds: 4.0,
        end_seconds: 7.0,
    };
    let trimmed = run(&src, &settings(10), JobKind::Trim, OutputMode::CopyBeside, Some(range)).await;
    assert_eq!(trimmed.note.as_deref(), Some("Exact cut (re-encoded)"));
    let out = probe(&trimmed.output_path).await;
    assert_duration(&out, 3.0);
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    let audio = out.audio_bitrates_bps[0].expect("output audio bitrate");
    eprintln!("exact cut audio: source {source_audio} bps, output {audio} bps");
    // A fixed 160k comes out near 140k on this tone; 96k stays near 96k.
    assert!(audio < 115_000, "audio {audio} bps, source {source_audio}");
}

fn has_temp_leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp-compressed") || name.contains(".retry"))
        .collect()
}

#[tokio::test]
async fn replace_mov_becomes_mp4() {
    let Some(env) = setup("replace_mov_becomes_mp4") else { return };
    let src = env.make(Clip {
        name: "clip.mov",
        fps: 120,
        ..Clip::default()
    });
    let final_path = env.dir.join("clip.mp4");
    let backup = env.dir.join("clip.squeeze-backup.mov");

    let result = run(&src, &settings(50), JobKind::Squeeze, OutputMode::Replace, None).await;
    assert_eq!(Path::new(&result.output_path), final_path.as_path());
    assert!(!src.exists(), "the .mov should be replaced");
    assert!(!backup.exists(), "no backup should be left");
    let out = probe(&final_path).await;
    assert!((fps(&out) - 60.0).abs() < 0.5, "fps {}", fps(&out));
    assert_eq!(out.audio_track_count, 1);
    assert_duration(&out, 3.0);
    assert!(has_temp_leftovers(&env.dir).is_empty());
}

#[tokio::test]
async fn replace_mov_crash_before_the_mp4_landed() {
    let Some(env) = setup("replace_mov_crash_before_the_mp4_landed") else { return };
    let src = env.make(Clip {
        name: "clip.mov",
        fps: 120,
        ..Clip::default()
    });
    let final_path = env.dir.join("clip.mp4");
    let backup = env.dir.join("clip.squeeze-backup.mov");
    // The original became the backup, then the app died before the .mp4 was
    // moved into place.
    std::fs::rename(&src, &backup).expect("fake crash");

    let result = run(&src, &settings(50), JobKind::Squeeze, OutputMode::Replace, None).await;
    assert_eq!(Path::new(&result.output_path), final_path.as_path());
    assert!(!src.exists());
    assert!(!backup.exists());
    let out = probe(&final_path).await;
    assert_duration(&out, 3.0);
}

#[tokio::test]
async fn replace_mov_crash_after_the_mp4_landed() {
    let Some(env) = setup("replace_mov_crash_after_the_mp4_landed") else { return };
    let src = env.make(Clip {
        name: "clip.mov",
        fps: 120,
        ..Clip::default()
    });
    let final_path = env.dir.join("clip.mp4");
    let backup = env.dir.join("clip.squeeze-backup.mov");

    // A finished replace, then put the backup back as if the app died before
    // deleting it.
    run(&src, &settings(50), JobKind::Squeeze, OutputMode::Replace, None).await;
    let original_bytes = std::fs::read(&final_path).expect("final");
    let finished = probe(&final_path).await;
    env.make(Clip {
        name: "clip.squeeze-backup.mov",
        fps: 120,
        ..Clip::default()
    });
    assert!(!src.exists() && backup.exists() && final_path.exists());

    // Recovery can't tell this .mp4 from one the user made, so it restores
    // the .mov and the replace then refuses to overwrite the .mp4. Nothing is
    // lost: both files are still there and both play.
    let err = ffmpeg::run_job(
        &src,
        &settings(50),
        OutputMode::Replace,
        None,
        None,
        JobKind::Squeeze,
        Arc::new(AtomicBool::new(false)),
        |_, _, _| {},
    )
    .await
    .expect_err("the .mp4 is in the way");
    assert!(err.to_string().contains("already exists"), "{err}");
    assert!(src.exists(), "the .mov should be restored");
    assert!(!backup.exists());
    assert_duration(&probe(&src).await, 3.0);
    assert_eq!(std::fs::read(&final_path).expect("final"), original_bytes);
    assert_duration(&finished, 3.0);
    assert!(has_temp_leftovers(&env.dir).is_empty());
}

#[tokio::test]
async fn keeps_every_audio_track() {
    let Some(env) = setup("keeps_every_audio_track") else { return };
    let src = env.dir.join("two-tracks.mp4");
    let args: Vec<String> = [
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=10",
        "-f", "lavfi", "-i", "sine=f=440:d=10",
        "-f", "lavfi", "-i", "sine=f=880:d=10",
        "-map", "0:v", "-map", "1:a", "-map", "2:a",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "4M",
        "-c:a", "aac", "-b:a", "192k", "-shortest",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([src.display().to_string()])
    .collect();
    assert!(env.system(&args), "couldn't generate two-tracks.mp4");
    assert_eq!(probe(&src).await.audio_track_count, 2);

    let (result, out) = squeeze(&src, &settings(2)).await;
    assert!(!result.skipped);
    assert_eq!(out.audio_track_count, 2);
    assert!(result.output_size_bytes <= 2 * MB, "{} bytes", result.output_size_bytes);
    assert_duration(&out, 10.0);
    std::fs::remove_file(&result.output_path).expect("clean up");

    let mut mute = settings(2);
    mute.mute_audio = true;
    let (result, out) = squeeze(&src, &mute).await;
    assert!(!result.skipped);
    assert_eq!(out.audio_track_count, 0);
    assert!(result.output_size_bytes <= 2 * MB, "{} bytes", result.output_size_bytes);
    assert_duration(&out, 10.0);
}

#[tokio::test]
async fn cancel_mid_encode_leaves_no_temp_files() {
    let Some(env) = setup("cancel_mid_encode_leaves_no_temp_files") else { return };
    // Long enough that the encode is still running when the flag is set.
    let src = env.make(Clip {
        seconds: 60.0,
        video_opts: &["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-b:v", "6M"],
        ..Clip::default()
    });

    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let started = Arc::new(AtomicBool::new(false));
    let seen = started.clone();
    let result = ffmpeg::run_job(
        &src,
        &settings(5),
        OutputMode::CopyBeside,
        None,
        None,
        JobKind::Squeeze,
        cancel,
        move |elapsed, _, _| {
            if elapsed > 0.5 {
                seen.store(true, std::sync::atomic::Ordering::SeqCst);
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        },
    )
    .await;

    assert!(started.load(std::sync::atomic::Ordering::SeqCst), "progress never started");
    assert!(
        matches!(result, Err(squeeze_lib::error::AppError::Cancelled)),
        "expected Cancelled, got {result:?}"
    );
    let leftovers = has_temp_leftovers(&env.dir);
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
    assert!(!env.dir.join("clip-squeezed.mp4").exists());
    assert!(src.exists());
}

#[tokio::test]
async fn variable_frame_rate_is_not_raised_to_60() {
    let Some(env) = setup("variable_frame_rate_is_not_raised_to_60") else { return };
    // Like a phone clip: a 600 Hz timescale and frames at irregular times,
    // about 30 a second on average. ffprobe reports r_frame_rate as 600/1.
    let src = env.make(Clip {
        name: "vfr.mov",
        fps: 1000,
        seconds: 4.0,
        audio: false,
        video_opts: &[
            "-vf", "select='lt(random(0),0.03)'",
            "-fps_mode", "vfr",
            "-video_track_timescale", "600",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "4M",
        ],
        ..Clip::default()
    });
    let source = probe(&src).await;
    let source_fps = fps(&source);
    assert!(source_fps > 20.0 && source_fps < 40.0, "source avg fps {source_fps}");

    let (result, out) = squeeze(&src, &settings(1)).await;
    assert!(!result.skipped);
    assert!(fps(&out) < 40.0, "fps raised to {}", fps(&out));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_duration(&out, source.duration_seconds);
    assert!(result.output_size_bytes <= MB);
    // No frames dropped or duplicated (the default fps_mode dropped ~25% here).
    let (before, after) = (frame_count(&src), frame_count(Path::new(&result.output_path)));
    assert_eq!(before, after, "source {before} frames, output {after}");
}

/// Decoded video frame count, read with the bundled ffprobe.
fn frame_count(path: &Path) -> u64 {
    let ffprobe = binaries::find("ffprobe").expect("bundled ffprobe");
    let out = Command::new(ffprobe)
        .args([
            "-v", "error", "-select_streams", "v:0", "-count_frames",
            "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("frame count")
}
