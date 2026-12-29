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

/// Average brightness (0-255 luma) of the first frame.
fn first_frame_luma(env: &Env, path: &Path) -> f64 {
    let raw = env.dir.join("luma.raw");
    assert!(env.system(&[
        "-i".into(),
        path.display().to_string(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        "extractplanes=y".into(),
        "-f".into(),
        "rawvideo".into(),
        raw.display().to_string(),
    ]));
    let data = std::fs::read(&raw).expect("raw frame");
    data.iter().map(|&b| b as f64).sum::<f64>() / data.len() as f64
}

#[tokio::test]
async fn hdr_becomes_normal_color() {
    let Some(env) = setup("hdr_becomes_normal_color") else { return };
    if !env.has_encoder("libx265") {
        skip("skipping hdr_becomes_normal_color: system ffmpeg has no libx265");
        return;
    }
    // Mid gray in each HDR curve, and where it belongs in normal video.
    for (transfer, expected) in [("arib-std-b67", 139.0), ("smpte2084", 171.0)] {
        let src = env.dir.join(format!("{transfer}.mp4"));
        let x265 = format!(
            "log-level=error:colorprim=bt2020:transfer={transfer}:colormatrix=bt2020nc:\
             master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400"
        );
        let args = [
            "-f", "lavfi", "-i", "color=0x808080:s=640x360:r=30:d=2",
            "-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-x265-params", &x265,
            "-color_primaries", "bt2020", "-color_trc", transfer, "-colorspace", "bt2020nc",
        ];
        let mut args: Vec<String> = args.map(String::from).to_vec();
        args.push(src.display().to_string());
        assert!(env.system(&args), "couldn't generate {transfer}");
        assert_eq!(probe(&src).await.color_transfer.as_deref(), Some(transfer));

        let mut mute = settings(50);
        mute.mute_audio = true;
        let squeezed = squeeze(&src, &settings(50)).await.0;
        let trimmed = run(&src, &mute, JobKind::Trim, OutputMode::CopyBeside, None).await;
        for result in [squeezed, trimmed] {
            let path = Path::new(&result.output_path);
            let out = probe(path).await;
            assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
            assert_eq!(out.color_transfer.as_deref(), Some("bt709"), "{transfer}");
            assert_eq!(out.color_primaries.as_deref(), Some("bt709"), "{transfer}");
            assert_eq!(out.color_space.as_deref(), Some("bt709"), "{transfer}");
            let luma = first_frame_luma(&env, path);
            assert!((luma - expected).abs() < 6.0, "{transfer} gray came out at {luma}");

            let info = Command::new(binaries::find("ffprobe").expect("bundled ffprobe"))
                .args(["-v", "error", "-show_streams", "-show_frames", "-read_intervals", "%+#1"])
                .arg(path)
                .output()
                .expect("ffprobe");
            let info = String::from_utf8_lossy(&info.stdout).to_string();
            assert!(!info.contains("Mastering display"), "{transfer} kept HDR metadata");
            assert!(!info.contains("Content light level"), "{transfer} kept HDR metadata");
        }
    }
}

/// An easy scene then a hard one. A single pass can't save bits for the
/// second and leaves part of the target unused (94.7% used here).
#[tokio::test]
async fn uneven_clip_fills_the_target() {
    let Some(env) = setup("uneven_clip_fills_the_target") else { return };
    let src = env.dir.join("uneven.mp4");
    let args = [
        "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=6",
        "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=6",
        "-filter_complex", "[1]noise=alls=12:allf=t[n];[0][n]concat",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20", "-preset", "veryfast",
    ];
    let mut args: Vec<String> = args.map(String::from).to_vec();
    args.push(src.display().to_string());
    assert!(env.system(&args), "couldn't generate the clip");

    let target = 3 * MB;
    assert!(std::fs::metadata(&src).expect("src").len() > 2 * target);
    let (result, _) = squeeze(&src, &settings(3)).await;
    let used = result.output_size_bytes as f64 / target as f64;
    println!("uneven clip used {:.1}% of the target", used * 100.0);
    assert!(!result.retried);
    assert!(used > 0.96 && used <= 1.0, "used {used} of the target");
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


// Other containers and codecs. The bundled build re-encodes everything it
// can decode into H.264/AAC mp4; trims stream copy only what plays from an mp4.

impl Env {
    /// A 4 s 640x360 clip with the given video and audio options, written
    /// to `name` (the extension picks the container).
    fn make_format(&self, name: &str, video_opts: &[&str], audio_opts: Option<&[&str]>) -> PathBuf {
        let path = self.dir.join(name);
        let mut args: Vec<String> = ["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=4"]
            .map(String::from)
            .to_vec();
        if audio_opts.is_some() {
            args.extend(
                ["-f", "lavfi", "-i", "sine=f=440:d=4:sample_rate=48000"].map(String::from),
            );
        }
        args.extend(video_opts.iter().map(|s| s.to_string()));
        if let Some(audio) = audio_opts {
            args.extend(audio.iter().map(|s| s.to_string()));
            args.push("-shortest".into());
        }
        args.push(path.display().to_string());
        assert!(self.system(&args), "couldn't generate {name}");
        path
    }

    fn has_encoders(&self, test: &str, names: &[&str]) -> bool {
        for name in names {
            if !self.has_encoder(name) {
                eprintln!("skipping {test}: system ffmpeg has no {name} encoder");
                return false;
            }
        }
        true
    }

    /// The codec tag of the first video stream (e.g. hvc1), from the
    /// ffprobe next to the system ffmpeg; None if there isn't one.
    fn video_tag(&self, path: &Path) -> Option<String> {
        let name = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };
        let out = Command::new(self.system_ffmpeg.with_file_name(name))
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .args(["stream=codec_tag_string", "-of", "default=nw=1:nk=1"])
            .arg(path)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

fn from_zero(seconds: f64) -> TrimRange {
    TrimRange {
        start_seconds: 0.0,
        end_seconds: seconds,
    }
}

async fn job_error(path: &Path, settings: &CompressionSettings, kind: JobKind) -> String {
    match ffmpeg::run_job(
        path,
        settings,
        OutputMode::CopyBeside,
        None,
        None,
        kind,
        Arc::new(AtomicBool::new(false)),
        |_, _, _| {},
    )
    .await
    {
        Ok(result) => panic!("expected an error, got {}", result.output_path),
        Err(e) => e.to_string(),
    }
}

fn muted(target_mb: u64) -> CompressionSettings {
    let mut s = settings(target_mb);
    s.mute_audio = true;
    s.audio_bitrate_kbps = 0;
    s
}

#[tokio::test]
async fn iphone_hevc_mov_squeezes_and_trims() {
    let test = "iphone_hevc_mov_squeezes_and_trims";
    let Some(env) = setup(test) else { return };
    if !env.has_encoders(test, &["libx265"]) {
        return;
    }
    let src = env.make_format(
        "IMG_0001.MOV",
        &["-c:v", "libx265", "-pix_fmt", "yuv420p", "-tag:v", "hvc1", "-b:v", "3M", "-x265-params", "log-level=error"],
        Some(&["-c:a", "aac"]),
    );
    let source_bytes = std::fs::metadata(&src).expect("source").len();

    let mut s = CompressionSettings::with_target_bytes(source_bytes / 2);
    s.keep_over_target = true;
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped);
    assert!(result.output_path.ends_with(".mp4"), "{}", result.output_path);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    assert_duration(&out, 4.0);

    // From the start: a stream copy, still HEVC and still tagged for Apple.
    let trimmed = run(&src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note, None, "should be a copy");
    assert_eq!(t.video_codec.as_deref(), Some("hevc"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    if let Some(tag) = env.video_tag(Path::new(&trimmed.output_path)) {
        assert_eq!(tag, "hvc1");
    }
    assert!((t.duration_seconds - 2.0).abs() <= 0.35, "duration {}", t.duration_seconds);
}

#[tokio::test]
async fn mov_with_pcm_audio_trims_to_aac() {
    let Some(env) = setup("mov_with_pcm_audio_trims_to_aac") else { return };
    let src = env.make_format(
        "camera.mov",
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"],
        Some(&["-c:a", "pcm_s16le"]),
    );
    // A copied trim keeps the H.264 but can't keep PCM: it would land in the
    // mp4 as ipcm, which most players skip.
    let trimmed = run(&src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note, None, "video should still be copied");
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    assert!((t.duration_seconds - 2.0).abs() <= 0.35, "duration {}", t.duration_seconds);

    // An exact cut from the middle, and a squeeze, both come out as AAC.
    let middle = TrimRange {
        start_seconds: 1.0,
        end_seconds: 3.0,
    };
    let cut = run(&src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(middle)).await;
    let c = probe(&cut.output_path).await;
    assert_eq!(c.audio_codec.as_deref(), Some("aac"));
    assert_duration(&c, 2.0);

    let s = CompressionSettings::with_target_bytes(std::fs::metadata(&src).expect("src").len() / 2);
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped);
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    assert_duration(&out, 4.0);
}

#[tokio::test]
async fn mkv_trims_copy_video_and_reencode_audio() {
    let test = "mkv_trims_copy_video_and_reencode_audio";
    let Some(env) = setup(test) else { return };
    if !env.has_encoders(test, &["libopus", "libx265", "ac3"]) {
        return;
    }
    let opus = env.make_format(
        "h264-opus.mkv",
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"],
        Some(&["-c:a", "libopus"]),
    );
    let trimmed = run(&opus, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note, None);
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));

    // mkv has no codec tags, so a plain copy would give hev1.
    let hevc = env.make_format(
        "hevc-ac3.mkv",
        &["-c:v", "libx265", "-pix_fmt", "yuv420p", "-b:v", "3M", "-x265-params", "log-level=error"],
        Some(&["-c:a", "ac3"]),
    );
    let trimmed = run(&hevc, &muted(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note, None);
    assert_eq!(t.video_codec.as_deref(), Some("hevc"));
    assert_eq!(t.audio_track_count, 0);
    if let Some(tag) = env.video_tag(Path::new(&trimmed.output_path)) {
        assert_eq!(tag, "hvc1");
    }

    let (result, out) = squeeze(&hevc, &CompressionSettings::with_target_bytes(std::fs::metadata(&hevc).expect("src").len() / 2)).await;
    assert!(!result.skipped);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    assert_duration(&out, 4.0);
}

#[tokio::test]
async fn webm_vp9_trims_to_h264() {
    let test = "webm_vp9_trims_to_h264";
    let Some(env) = setup(test) else { return };
    if !env.has_encoders(test, &["libvpx-vp9", "libopus"]) {
        return;
    }
    let src = env.make_format(
        "screen.webm",
        &["-c:v", "libvpx-vp9", "-b:v", "3M", "-deadline", "realtime", "-cpu-used", "8"],
        Some(&["-c:a", "libopus"]),
    );
    // VP9 in an mp4 doesn't play on Apple devices, so even a cut from 0 is
    // re-encoded.
    let trimmed = run(&src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note.as_deref(), Some("Exact cut (re-encoded)"));
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    assert_duration(&t, 2.0);

    let muted_only = run(&src, &muted(50), JobKind::Trim, OutputMode::CopyBeside, None).await;
    let m = probe(&muted_only.output_path).await;
    assert_eq!(m.video_codec.as_deref(), Some("h264"));
    assert_eq!(m.audio_track_count, 0);
    assert_duration(&m, 4.0);

    let (result, out) = squeeze(&src, &muted(50)).await;
    assert!(!result.skipped);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.audio_track_count, 0);
}

#[tokio::test]
async fn avi_cuts_from_the_start() {
    let test = "avi_cuts_from_the_start";
    let Some(env) = setup(test) else { return };
    if !env.has_encoders(test, &["libmp3lame"]) {
        return;
    }
    // Seeking an AVI to 0 fails, and H.264 copied out of AVI has no pts.
    let h264 = env.make_format(
        "h264.avi",
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"],
        Some(&["-c:a", "libmp3lame"]),
    );
    let trimmed = run(&h264, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(trimmed.note.as_deref(), Some("Exact cut (re-encoded)"));
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    assert_duration(&t, 2.0);

    let squeezed = run(&h264, &settings(50), JobKind::Squeeze, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    assert_duration(&probe(&squeezed.output_path).await, 2.0);

    let xvid = env.make_format(
        "divx.avi",
        &["-c:v", "mpeg4", "-vtag", "XVID", "-b:v", "3M"],
        Some(&["-c:a", "libmp3lame"]),
    );
    let trimmed = run(&xvid, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    assert_duration(&t, 2.0);
}

#[tokio::test]
async fn undecodable_streams_get_a_plain_error() {
    let test = "undecodable_streams_get_a_plain_error";
    let Some(env) = setup(test) else { return };
    // WavPack audio and MagicYUV video: real formats the bundled build
    // leaves out.
    let wavpack = env.make_format(
        "wavpack.mkv",
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"],
        Some(&["-c:a", "wavpack"]),
    );
    let err = job_error(&wavpack, &CompressionSettings::with_target_bytes(256 * 1024), JobKind::Squeeze).await;
    assert!(err.contains("audio (wavpack)") && err.contains("Mute audio"), "{err}");
    // Muting drops the stream, so the video still goes through.
    let (result, out) = squeeze(&wavpack, &muted(50)).await;
    assert!(!result.skipped);
    assert_eq!(out.audio_track_count, 0);

    let magicyuv = env.make_format("magicyuv.avi", &["-c:v", "magicyuv"], None);
    let err = job_error(&magicyuv, &muted(50), JobKind::Squeeze).await;
    assert!(err.contains("video (magicyuv)"), "{err}");
    let err = job_error(&magicyuv, &muted(50), JobKind::Trim).await;
    assert!(err.contains("video (magicyuv)"), "{err}");
}

#[tokio::test]
async fn phone_3gp_squeezes_and_trims() {
    let Some(env) = setup("phone_3gp_squeezes_and_trims") else { return };
    let src = env.make_format(
        "VID_0001.3gp",
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"],
        Some(&["-c:a", "aac"]),
    );
    let s = CompressionSettings::with_target_bytes(std::fs::metadata(&src).expect("src").len() / 2);
    let (result, out) = squeeze(&src, &s).await;
    assert!(!result.skipped);
    assert!(result.output_path.ends_with("VID_0001-squeezed.mp4"), "{}", result.output_path);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    assert_duration(&out, 4.0);

    let trimmed = run(&src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(from_zero(2.0))).await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(t.audio_codec.as_deref(), Some("aac"));
    assert!((t.duration_seconds - 2.0).abs() <= 0.35, "duration {}", t.duration_seconds);
}

// Formats the sidecar gained with dav1d, zlib and the extra demuxers and
// decoders in scripts/ffmpeg/configure-flags.sh.

impl Env {
    /// Runs the system ffmpeg with `args` and writes `name` in the test dir.
    fn make_with(&self, name: &str, args: &[&str]) -> PathBuf {
        let path = self.dir.join(name);
        let mut all: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        all.push(path.display().to_string());
        assert!(self.system(&all), "couldn't generate {name}");
        path
    }

    /// Frames the system ffmpeg's idet filter reads as interlaced.
    fn interlaced_frames(&self, path: &Path) -> u64 {
        let out = Command::new(&self.system_ffmpeg)
            .args(["-hide_banner", "-i"])
            .arg(path)
            .args(["-vf", "idet", "-an", "-f", "null", "-"])
            .output()
            .expect("run idet");
        let log = String::from_utf8_lossy(&out.stderr);
        // Some ffmpeg builds print an empty summary first: the last one counts.
        let line = log
            .lines()
            .filter(|l| l.contains("Multi frame detection"))
            .last()
            .unwrap_or_else(|| panic!("no idet summary: {log}"));
        let count = |key: &str| -> u64 {
            line.split(key)
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };
        count("TFF:") + count("BFF:")
    }
}

/// 4 s with tone, the same for every container test below.
const TESTSRC: [&str; 8] = ["-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=4", "-f", "lavfi", "-i", "sine=f=440:d=4:sample_rate=48000"];

/// Half the source's size, so the squeeze can't be skipped.
fn half_of(src: &Path) -> CompressionSettings {
    CompressionSettings::with_target_bytes(std::fs::metadata(src).expect("src").len() / 2)
}

/// Squeezes (returning the output) and trims `src`, checking both are H.264.
async fn squeezes_and_trims(src: &Path, duration: f64) -> Media {
    let (result, out) = squeeze(src, &half_of(src)).await;
    assert!(!result.skipped);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.pix_fmt.as_deref(), Some("yuv420p"));
    assert_duration(&out, duration);

    let trimmed = run(src, &settings(50), JobKind::Trim, OutputMode::CopyBeside, Some(TrimRange {
        start_seconds: 1.0,
        end_seconds: 3.0,
    }))
    .await;
    let t = probe(&trimmed.output_path).await;
    assert_eq!(t.video_codec.as_deref(), Some("h264"));
    assert!((t.duration_seconds - 2.0).abs() <= 0.2, "trim duration {}", t.duration_seconds);
    out
}

#[tokio::test]
async fn av1_decodes_with_dav1d() {
    let test = "av1_decodes_with_dav1d";
    let Some(env) = setup(test) else { return };
    let Some(av1) = ["libsvtav1", "libaom-av1"].into_iter().find(|e| env.has_encoder(e)) else {
        skip(&format!("skipping {test}: system ffmpeg has no AV1 encoder"));
        return;
    };
    let mut opts = vec!["-c:v", av1, "-b:v", "1M"];
    opts.extend(if av1 == "libsvtav1" { ["-preset", "12"] } else { ["-cpu-used", "8"] });
    for name in ["av1.mp4", "av1.mkv"] {
        let src = env.make_format(name, &opts, Some(&["-c:a", "libopus"]));
        let out = squeezes_and_trims(&src, 4.0).await;
        assert_eq!(out.audio_codec.as_deref(), Some("aac"), "{name}");
    }
}

#[tokio::test]
async fn camera_pcm_and_phone_amr_audio_decode() {
    let test = "camera_pcm_and_phone_amr_audio_decode";
    let Some(env) = setup(test) else { return };
    let video = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-b:v", "3M"];
    let mut sources = vec![
        env.make_format("pcm24.mov", &video, Some(&["-c:a", "pcm_s24be"])),
        env.make_format("alaw.mov", &video, Some(&["-c:a", "pcm_alaw", "-ar", "8000", "-ac", "1"])),
        env.make_format("ima.mov", &video, Some(&["-c:a", "adpcm_ima_qt"])),
    ];
    if env.has_encoders(test, &["libopencore_amrnb"]) {
        sources.push(env.make_format(
            "amr.3gp",
            &video,
            Some(&["-c:a", "libopencore_amrnb", "-ar", "8000", "-ac", "1", "-b:a", "12.2k"]),
        ));
    }
    for src in sources {
        let (_, out) = squeeze(&src, &half_of(&src)).await;
        assert_eq!(out.audio_codec.as_deref(), Some("aac"), "{}", src.display());
        assert_duration(&out, 4.0);
    }
}

#[tokio::test]
async fn interlaced_mts_is_deinterlaced() {
    let test = "interlaced_mts_is_deinterlaced";
    let Some(env) = setup(test) else { return };
    // 1080i50 like an AVCHD camcorder: fields from a moving 50p source, H.264
    // coded interlaced, AC-3 audio in MPEG-TS (which starts at about 1.4 s).
    let src = env.make_with("00001.MTS", &[
        "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=50:d=4",
        "-f", "lavfi", "-i", "sine=f=440:d=4:sample_rate=48000",
        "-vf", "tinterlace=mode=interleave_top,setfield=tff",
        "-c:v", "libx264", "-flags", "+ildct+ilme", "-x264-params", "tff=1",
        "-pix_fmt", "yuv420p", "-b:v", "8M", "-c:a", "ac3", "-shortest", "-f", "mpegts",
    ]);
    assert!(env.interlaced_frames(&src) > 50, "source should read as interlaced");

    let (result, out) = squeeze(&src, &settings(3)).await;
    assert!(!result.skipped);
    assert_eq!(out.video_codec.as_deref(), Some("h264"));
    assert_eq!(out.audio_codec.as_deref(), Some("aac"));
    assert!((fps(&out) - 25.0).abs() < 0.1, "fps {}", fps(&out));
    assert_duration(&out, 4.0);
    let combed = env.interlaced_frames(Path::new(&result.output_path));
    assert!(combed <= 5, "{combed} frames still look interlaced");

    // One keyframe, at the start: a cut later in an MPEG-TS has to decode
    // its way there, since the container has no index to seek by.
    squeezes_and_trims(&src, 4.0).await;
    let cut = run(&src, &settings(3), JobKind::Squeeze, OutputMode::CopyBeside, Some(TrimRange {
        start_seconds: 1.5,
        end_seconds: 3.5,
    }))
    .await;
    let c = probe(&cut.output_path).await;
    assert_eq!(c.video_codec.as_deref(), Some("h264"), "squeeze with a cut lost the video");
    assert_duration(&c, 2.0);
}

#[tokio::test]
async fn mpeg_program_and_transport_streams() {
    let test = "mpeg_program_and_transport_streams";
    let Some(env) = setup(test) else { return };
    let mpg = ["-c:v", "mpeg2video", "-b:v", "4M", "-c:a", "mp2", "-shortest"];
    let mut args: Vec<&str> = TESTSRC.to_vec();
    args.extend(mpg);
    for name in ["dvd.mpg", "VTS_01_1.VOB", "broadcast.ts", "camera.m2ts"] {
        let mut a = args.clone();
        if name.ends_with("ts") {
            a.extend(["-f", "mpegts"]);
        } else {
            a.extend(["-f", "dvd"]);
        }
        let src = env.make_with(name, &a);
        squeezes_and_trims(&src, 4.0).await;
    }
}

#[tokio::test]
async fn ogv_dv_and_old_avi_codecs() {
    let test = "ogv_dv_and_old_avi_codecs";
    let Some(env) = setup(test) else { return };
    let mut sources = Vec::new();
    if env.has_encoders(test, &["libtheora", "libvorbis"]) {
        sources.push(env.make_format("clip.ogv", &["-c:v", "libtheora", "-q:v", "6"], Some(&["-c:a", "libvorbis"])));
    }
    // DV only takes its own frame sizes and rates.
    sources.push(env.make_with("tape.dv", &[
        "-f", "lavfi", "-i", "testsrc2=s=720x576:r=25:d=4",
        "-f", "lavfi", "-i", "sine=f=440:d=4:sample_rate=48000",
        "-c:v", "dvvideo", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", "-ac", "2", "-shortest",
    ]));
    sources.push(env.make_format("divx3.avi", &["-c:v", "msmpeg4", "-b:v", "3M"], Some(&["-c:a", "mp2"])));
    sources.push(env.make_format("screen.mov", &["-c:v", "png"], Some(&["-c:a", "aac"])));
    sources.push(env.make_format("animation.mov", &["-c:v", "qtrle"], Some(&["-c:a", "aac"])));
    for src in sources {
        squeezes_and_trims(&src, 4.0).await;
    }
}

#[tokio::test]
async fn bundled_ffmpeg_can_decode_check_a_file() {
    let Some(env) = setup("bundled_ffmpeg_can_decode_check_a_file") else { return };
    let src = env.make_format("check.mp4", &["-c:v", "libx264", "-pix_fmt", "yuv420p"], Some(&["-c:a", "aac"]));
    // A full decode with no output: needs the wrapped_avframe encoder.
    let out = Command::new(binaries::find("ffmpeg").expect("bundled ffmpeg"))
        .args(["-hide_banner", "-v", "error", "-xerror", "-i"])
        .arg(&src)
        .args(["-f", "null", "-"])
        .output()
        .expect("run bundled ffmpeg");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}
