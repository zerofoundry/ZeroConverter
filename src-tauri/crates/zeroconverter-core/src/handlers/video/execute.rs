//! Video conversions. Container changes copy streams whenever the target can
//! hold them; everything is written to a workspace next to the output and
//! renamed into place only on success, like the other handlers.
use crate::handlers::audio::shape::AudioOptions;
use std::path::{Path, PathBuf};

use super::ffmpeg::{self, Ffmpeg};
use super::formats::{target_of, AudioTarget, Container, Target};
use super::media::{self, MediaInfo};
use super::plan;
use super::run::{self, Run, RunError};
use crate::app_error::AppError;
use crate::conversion::traits::ExecContext;
use crate::conversion::types::{ConversionRequest, ConversionResult};

pub const FFMPEG_MISSING: &str = "FFmpeg is needed for this conversion. Download it in ZeroConverter under Settings → Video, or install FFmpeg and put it on PATH.";

fn cancelled() -> AppError {
    AppError::Cancelled
}

fn map_run(e: RunError) -> AppError {
    match e {
        RunError::Cancelled => cancelled(),
        RunError::Failed(m) => AppError::Execute(m),
        RunError::Spawn(m) => AppError::Execute(format!("Could not start FFmpeg: {m}")),
        RunError::Short(m) => AppError::Execute(m),
    }
}

fn ok(output: &Path, message: String) -> ConversionResult {
    ConversionResult {
        success: true,
        output_path: Some(output.to_string_lossy().into_owned()),
        message,
        input_integrity: None,
        output_integrity: None,
    }
}

struct Workspace {
    inner: zero_fs::TempWorkspace,
}

impl Workspace {
    fn next_to(output: &Path) -> Result<Self, AppError> {
        let parent = match output.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        zero_fs::TempWorkspace::create(parent)
            .map(|inner| Self { inner })
            .map_err(|e| AppError::Execute(format!("Failed to create video workspace: {e}")))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.inner.path().join(name)
    }
}

fn commit(temporary: &Path, output: &Path, clobber: zero_fs::Clobber) -> Result<(), AppError> {
    zero_fs::commit(temporary, output, clobber)
        .map_err(|e| AppError::Io(format!("Failed to save the video file: {e}")))
}

fn quality_of(request: &ConversionRequest) -> u8 {
    request
        .options
        .get("quality")
        .and_then(|q| q.as_u64())
        .map_or(90, |q| q.clamp(1, 100) as u8)
}

/// The `max_height` a request asks for (checked by `validate`).
fn max_height_of(request: &ConversionRequest) -> Option<u32> {
    request
        .options
        .get(super::MAX_HEIGHT.key)
        .and_then(|h| h.as_u64())
        .and_then(|h| u32::try_from(h).ok())
}

fn require_ffmpeg() -> Result<Ffmpeg, AppError> {
    ffmpeg::locate().ok_or_else(|| AppError::Execute(FFMPEG_MISSING.into()))
}

fn read_media(ff: &Ffmpeg, input: &Path) -> Result<MediaInfo, AppError> {
    media::probe(ff, input).map_err(|e| AppError::Execute(e.to_string()))
}

pub fn execute_video(
    request: &ConversionRequest,
    ctx: &ExecContext,
) -> Result<ConversionResult, AppError> {
    let input = Path::new(&request.input_path);
    let output = Path::new(&request.output_path);
    let target = target_of(&request.output_format.0).ok_or_else(|| {
        AppError::Execute(format!(
            "Unsupported video output format: {}",
            request.output_format.0
        ))
    })?;
    if ctx.is_cancelled() {
        return Err(cancelled());
    }
    match target {
        Target::Container(c) => to_container(
            input,
            output,
            c,
            quality_of(request),
            max_height_of(request),
            request.clobber(),
            ctx,
        ),
        Target::Gif => to_gif(input, output, request.clobber(), ctx),
        Target::Audio(a) => extract_audio(
            input,
            output,
            a,
            &AudioOptions::parse_for(&request.output_format.0, &request.options)?,
            ctx,
        ),
    }
}

// ── container change ────────────────────────────────────────────────────────

/// `+faststart` writes the finished file a second time, in silence. On a slow
/// disk that takes a huge file past `run`'s stall limit, and all the work
/// would be lost at the very end. It only helps playing from the web.
const FASTSTART_MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;

fn to_container(
    input: &Path,
    output: &Path,
    target: Container,
    quality: u8,
    max_height: Option<u32>,
    clobber: zero_fs::Clobber,
    ctx: &ExecContext,
) -> Result<ConversionResult, AppError> {
    let ff = require_ffmpeg()?;
    ctx.report(1.0, "Reading streams...");
    let info = read_media(&ff, input)?;
    let work = Workspace::next_to(output)?;
    let temporary = work.file("video.tmp");

    let candidates: Vec<Option<&str>> = if plan::needs_h264(target, &info, max_height) {
        let found = ffmpeg::h264_candidates(&ff);
        if found.is_empty() {
            return Err(AppError::Execute(
                "This FFmpeg has no usable H.264 encoder (Media Foundation, NVENC, QSV, AMF or OpenH264).".into(),
            ));
        }
        found.into_iter().map(Some).collect()
    } else {
        vec![None]
    };

    let mut last_error = None;
    let mut chosen = None;
    for encoder in candidates {
        let plan = plan::plan_container(target, &info, encoder, quality, max_height);
        let mut args = plan.args.clone();
        if std::fs::metadata(input).is_ok_and(|m| m.len() > FASTSTART_MAX_BYTES) {
            args.retain(|a| a != "-movflags" && a != "+faststart");
        }
        args.extend(["-f".into(), target.muxer().into()]);
        let label = if plan.copies_picture_and_sound() {
            "Copying streams..."
        } else {
            "Re-encoding..."
        };
        let attempt = run::run(
            &Run {
                ff: &ff,
                args,
                output: &temporary,
                duration: info.duration,
                expect_seconds: plan::expected_container_seconds(&info),
                lo: 2.0,
                hi: 100.0,
                label,
            },
            ctx,
            input,
        );
        match attempt {
            Ok(()) => {
                chosen = Some(plan);
                break;
            }
            Err(RunError::Cancelled) => return Err(cancelled()),
            // The source itself is short: another encoder will not help.
            Err(e @ RunError::Short(_)) => return Err(map_run(e)),
            // A hardware encoder can be listed yet fail to start: try the next.
            Err(e) => last_error = Some(map_run(e)),
        }
    }
    let Some(plan) = chosen else {
        return Err(last_error.unwrap_or_else(|| AppError::Execute("FFmpeg failed".into())));
    };
    commit(&temporary, output, clobber)?;
    Ok(ok(output, describe(target, &plan)))
}

fn describe(target: Container, plan: &plan::ContainerPlan) -> String {
    let name = match target {
        Container::Mp4 => "MP4",
        Container::Mkv => "MKV",
        Container::Mov => "MOV",
        Container::Webm => "WebM",
    };
    let mut text = if plan.is_pure_copy() {
        format!("Converted to {name} without re-encoding")
    } else {
        let mut parts = Vec::new();
        if let Some(enc) = &plan.video_encoder {
            let codec = if enc == plan::VP9 { "VP9" } else { "H.264" };
            parts.push(format!("video re-encoded to {codec} ({enc})"));
        } else {
            parts.push("video copied".into());
        }
        if plan.audio_reencoded > 0 {
            parts.push(format!(
                "{} audio track(s) re-encoded",
                plan.audio_reencoded
            ));
        }
        if plan.subs_converted > 0 {
            parts.push(format!(
                "{} subtitle track(s) converted to {} (styling may be lost)",
                plan.subs_converted,
                plan.subs_converted_to.unwrap_or("text")
            ));
        }
        format!("Converted to {name}: {}", parts.join(", "))
    };
    if !plan.dropped.is_empty() {
        text.push_str(&format!(". Not carried over: {}", plan.dropped.join(", ")));
    }
    text
}

// ── GIF ─────────────────────────────────────────────────────────────────────

fn to_gif(
    input: &Path,
    output: &Path,
    clobber: zero_fs::Clobber,
    ctx: &ExecContext,
) -> Result<ConversionResult, AppError> {
    let ff = require_ffmpeg()?;
    ctx.report(1.0, "Reading streams...");
    let info = read_media(&ff, input)?;
    // Palette and frames both come from this stream, the one a container
    // change keeps.
    let Some(index) = info.primary_video().map(|v| v.index) else {
        return Err(AppError::Execute(
            "This file has no video to turn into a GIF".into(),
        ));
    };
    if info.duration.is_some_and(|d| d > plan::GIF_MAX_SECONDS) {
        return Err(AppError::Execute(format!(
            "GIF output is limited to {} minutes of video. Trim the clip first.",
            plan::GIF_MAX_SECONDS / 60.0
        )));
    }
    let work = Workspace::next_to(output)?;
    let palette = work.file("palette.png");
    let temporary = work.file("video.tmp");

    run::run(
        &Run {
            ff: &ff,
            args: plan::gif_palette_args(index),
            output: &palette,
            duration: info.duration,
            // One image, written at the end: no length to check.
            expect_seconds: None,
            lo: 2.0,
            hi: 40.0,
            label: "Building color palette...",
        },
        ctx,
        input,
    )
    .map_err(map_run)?;

    // Second pass reads the source again, with the palette as input 1.
    let args = plan::gif_frames_args(index, &palette.to_string_lossy());
    run::run(
        &Run {
            ff: &ff,
            args,
            output: &temporary,
            duration: info.duration,
            expect_seconds: plan::expected_gif_seconds(&info),
            lo: 40.0,
            hi: 100.0,
            label: "Writing GIF...",
        },
        ctx,
        input,
    )
    .map_err(map_run)?;
    commit(&temporary, output, clobber)?;
    Ok(ok(
        output,
        "Converted to GIF (15 fps, up to 480 px wide, 256-color palette)".into(),
    ))
}

// ── audio extraction ────────────────────────────────────────────────────────

/// An audio file to a target only FFmpeg writes (M4A, AAC): the same path as
/// a video's audio track, stream copy when the source is already AAC.
pub fn audio_via_ffmpeg(
    request: &ConversionRequest,
    ctx: &ExecContext,
) -> Result<ConversionResult, AppError> {
    let Some(Target::Audio(target)) = target_of(&request.output_format.0) else {
        return Err(AppError::Execute(format!(
            "Unsupported audio output format: {}",
            request.output_format.0
        )));
    };
    if ctx.is_cancelled() {
        return Err(cancelled());
    }
    extract_audio(
        Path::new(&request.input_path),
        Path::new(&request.output_path),
        target,
        &AudioOptions::parse_for(&request.output_format.0, &request.options)?,
        ctx,
    )
    .map(|mut done| {
        // An audio file is converted, not extracted from a video.
        done.message = format!("Converted to {}", audio_id(target).to_uppercase());
        done
    })
}

fn audio_id(a: AudioTarget) -> &'static str {
    match a {
        AudioTarget::Wav => "wav",
        AudioTarget::Mp3 => "mp3",
        AudioTarget::Flac => "flac",
        AudioTarget::Ogg => "ogg",
        AudioTarget::Aiff => "aiff",
        AudioTarget::Opus => "opus",
        AudioTarget::M4a => "m4a",
        AudioTarget::Aac => "aac",
    }
}

fn extract_audio(
    input: &Path,
    output: &Path,
    target: AudioTarget,
    options: &AudioOptions,
    ctx: &ExecContext,
) -> Result<ConversionResult, AppError> {
    let clobber = crate::conversion::types::clobber(options.overwrite);
    let encoder = crate::handlers::audio::formats::find(audio_id(target)).and_then(|m| m.encoder);
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // MP4/MOV with an AAC/MP3/... track: the pure-Rust decoder handles it, so
    // no FFmpeg (and no download) is needed. Anything it cannot read falls
    // through to FFmpeg.
    if let (Some(encode), "mp4" | "m4v" | "mov") = (encoder, ext.as_str()) {
        ctx.report(5.0, "Decoding audio...");
        if let Ok(done) = encode(input, output, options) {
            return Ok(done);
        }
        if ctx.is_cancelled() {
            return Err(cancelled());
        }
    }

    let ff = require_ffmpeg()?;
    ctx.report(1.0, "Reading streams...");
    let info = read_media(&ff, input)?;
    let no_audio = || AppError::Execute("This video has no audio track".into());
    let work = Workspace::next_to(output)?;
    let temporary = work.file("audio.tmp");

    if let Some(args) = plan::plan_audio_direct(target, &info, options) {
        run::run(
            &Run {
                ff: &ff,
                args,
                output: &temporary,
                duration: info.duration,
                expect_seconds: plan::expected_audio_seconds(&info),
                lo: 2.0,
                hi: 100.0,
                label: "Extracting audio...",
            },
            ctx,
            input,
        )
        .map_err(map_run)?;
        commit(&temporary, output, clobber)?;
        return Ok(ok(
            output,
            format!("Extracted audio to {}", audio_id(target).to_uppercase()),
        ));
    }

    let args = plan::plan_audio_wav(target, &info, options).ok_or_else(no_audio)?;
    if target == AudioTarget::Wav {
        run::run(
            &Run {
                ff: &ff,
                args,
                output: &temporary,
                duration: info.duration,
                expect_seconds: plan::expected_audio_seconds(&info),
                lo: 2.0,
                hi: 100.0,
                label: "Extracting audio...",
            },
            ctx,
            input,
        )
        .map_err(map_run)?;
        commit(&temporary, output, clobber)?;
        return Ok(ok(output, "Extracted audio to WAV".into()));
    }

    let wav = work.file("audio.wav");
    run::run(
        &Run {
            ff: &ff,
            args,
            output: &wav,
            duration: info.duration,
            expect_seconds: plan::expected_audio_seconds(&info),
            lo: 2.0,
            hi: 70.0,
            label: "Extracting audio...",
        },
        ctx,
        input,
    )
    .map_err(map_run)?;
    if ctx.is_cancelled() {
        return Err(cancelled());
    }
    ctx.report(75.0, "Encoding audio...");
    let encode = encoder.ok_or_else(|| {
        AppError::Execute(format!(
            "No encoder for {}",
            audio_id(target).to_uppercase()
        ))
    })?;
    encode(&wav, output, options)?;
    Ok(ok(
        output,
        format!("Extracted audio to {}", audio_id(target).to_uppercase()),
    ))
}

#[cfg(test)]
mod tests {
    //! Real conversions run explicitly in CI after checking both helpers.
    //! Clips are made with encoders every FFmpeg build has (mpeg4, aac).
    use super::*;
    use crate::conversion::types::AssetFamily;
    use crate::test_utils::make_request;

    fn make(ff: &Ffmpeg, args: &[&str]) {
        let out = ffmpeg::command(&ff.ffmpeg)
            .args(["-v", "error", "-y"])
            .args(args)
            .output()
            .expect("run ffmpeg");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn path(p: &Path) -> &str {
        p.to_str().expect("utf-8 temp path")
    }

    fn convert(input: &Path, out_dir: &Path, target: &str) -> Result<PathBuf, AppError> {
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("x");
        let out = out_dir.join(format!("{stem}.{target}"));
        let request = make_request(AssetFamily::Video, input, &out, target, None);
        execute_video(&request, &ExecContext::none())?;
        Ok(out)
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read output dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// 4 s of MPEG-4 video with B-frames and AAC audio, moov at the front.
    fn clip_with_b_frames(ff: &Ffmpeg, to: &Path) {
        make(
            ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x90:rate=25:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=4",
                "-c:v",
                "mpeg4",
                "-bf",
                "2",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
                "-shortest",
                path(to),
            ],
        );
    }

    /// The audit's case: a file cut off in the middle (a broken download).
    /// FFmpeg copies what is there and exits 0; that must not be a success.
    #[test]
    #[ignore = "requires FFmpeg and FFprobe"]
    fn a_cut_off_source_fails_and_saves_nothing() {
        let ff = ffmpeg::locate().expect("these tests require FFmpeg and FFprobe");
        let dir = tempfile::tempdir().unwrap();
        let whole = dir.path().join("whole.mp4");
        clip_with_b_frames(&ff, &whole);
        let bytes = std::fs::read(&whole).unwrap();
        let cut = dir.path().join("cut.mp4");
        std::fs::write(&cut, &bytes[..bytes.len() * 65 / 100]).unwrap();
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&out_dir).unwrap();
        for target in ["mkv", "mov"] {
            let result = convert(&cut, &out_dir, target);
            assert!(
                matches!(&result, Err(AppError::Execute(m)) if m.contains("cut short")),
                "{target}: {result:?}"
            );
        }
        assert!(leftovers(&out_dir).is_empty(), "{:?}", leftovers(&out_dir));
    }

    /// A subtitle that has to be converted is not "without re-encoding".
    #[test]
    fn converted_subtitles_are_reported() {
        let info = media::parse(
            r#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"h264","width":64,"height":48},
              {"index":1,"codec_type":"audio","codec_name":"aac","channels":2},
              {"index":2,"codec_type":"subtitle","codec_name":"ass"}],
              "format":{"duration":"5"}}"#,
        )
        .unwrap();
        let p = plan::plan_container(Container::Mp4, &info, None, 90, None);
        assert!(!p.is_pure_copy());
        let text = describe(Container::Mp4, &p);
        assert!(!text.contains("without re-encoding"), "{text}");
        assert!(
            text.contains("1 subtitle track(s) converted to mov_text"),
            "{text}"
        );
        assert!(text.contains("video copied"), "{text}");
        // The same file into MKV keeps the ASS track as it is.
        let p = plan::plan_container(Container::Mkv, &info, None, 90, None);
        assert!(p.is_pure_copy());
        assert!(describe(Container::Mkv, &p).contains("without re-encoding"));
    }

    /// Two video streams, the larger second: the GIF's palette and its
    /// frames both come from the main (first) stream, the one a container
    /// change keeps.
    #[test]
    #[ignore = "requires FFmpeg and FFprobe"]
    fn a_gif_is_made_from_the_main_video_stream_only() {
        let ff = ffmpeg::locate().expect("these tests require FFmpeg and FFprobe");
        let dir = tempfile::tempdir().unwrap();
        let two = dir.path().join("two.mkv");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=160x90:d=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:d=1",
                "-map",
                "0",
                "-map",
                "1",
                "-c:v",
                "mpeg4",
                // FFmpeg's own pick (used by a bare `-vf`) prefers the
                // default-flagged stream: make that the second one.
                "-disposition:v:0",
                "0",
                "-disposition:v:1",
                "default",
                path(&two),
            ],
        );
        let gif = convert(&two, dir.path(), "gif").expect("gif");
        let frame = image::open(&gif).expect("decode gif").to_rgb8();
        assert_eq!(frame.dimensions(), (160, 90), "the first stream's size");
        let [r, g, b] = frame.get_pixel(10, 10).0;
        assert!(r > 200 && g < 60 && b < 60, "red, got {r},{g},{b}");
    }

    /// Complete clips that are not tidy: B-frames, audio longer than the
    /// picture, variable frame rate, a subtitle that ends long after the
    /// picture. None of them may be refused as "cut short".
    #[test]
    #[ignore = "requires FFmpeg and FFprobe"]
    fn complete_clips_are_never_refused_as_short() {
        let ff = ffmpeg::locate().expect("these tests require FFmpeg and FFprobe");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&out_dir).unwrap();

        let b_frames = src.join("bframes.mp4");
        clip_with_b_frames(&ff, &b_frames);

        // 3 s of picture, 3.6 s of sound; as MKV the lengths are tags.
        let long_audio_mp4 = src.join("longaudio.mp4");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x90:rate=25:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=3.6",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                path(&long_audio_mp4),
            ],
        );
        let long_audio = src.join("longaudio.mkv");
        make(
            &ff,
            &["-i", path(&long_audio_mp4), "-c", "copy", path(&long_audio)],
        );

        // 30 fps for two seconds, then 10 fps.
        let vfr = src.join("vfr.mp4");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x90:rate=30:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=6",
                "-vf",
                "setpts='if(lt(N\\,60)\\,N/30\\,2+(N-60)/10)/TB'",
                "-fps_mode",
                "vfr",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-shortest",
                path(&vfr),
            ],
        );

        // A subtitle until 10 s over 3.6 s of audio and video.
        let srt = src.join("late.srt");
        std::fs::write(
            &srt,
            "1\n00:00:00,000 --> 00:00:01,000\nhi\n\n2\n00:00:09,000 --> 00:00:10,000\nbye\n",
        )
        .unwrap();
        let long_sub = src.join("longsub.mkv");
        make(
            &ff,
            &[
                "-i",
                path(&long_audio_mp4),
                "-i",
                path(&srt),
                "-map",
                "0",
                "-map",
                "1",
                "-c",
                "copy",
                "-c:s",
                "srt",
                path(&long_sub),
            ],
        );

        let cases: &[(&Path, &[&str])] = &[
            (&b_frames, &["mkv", "mov", "webm", "gif"]),
            (
                &long_audio,
                &["mp4", "mov", "gif", "wav", "flac", "m4a", "aac"],
            ),
            (&vfr, &["mkv", "gif"]),
            (&long_sub, &["mp4", "webm", "wav"]),
        ];
        for (input, targets) in cases {
            for target in *targets {
                let out = convert(input, &out_dir, target)
                    .unwrap_or_else(|e| panic!("{} -> {target}: {e}", input.display()));
                assert!(out.is_file(), "{}", out.display());
            }
        }
        assert!(
            !leftovers(&out_dir)
                .iter()
                .any(|n| n.starts_with("zero_tmp_")),
            "{:?}",
            leftovers(&out_dir)
        );
    }

    /// Complete files whose lengths ffprobe estimates or over-counts: a VBR
    /// MP3 without a Xing header and a raw AAC file (both estimated from
    /// the bitrate), a slideshow whose frames last 4 s each, and an MKV
    /// whose only stated length is the segment's, which counts a subtitle
    /// that ends after the picture. None of them may be refused as short.
    #[test]
    #[ignore = "requires FFmpeg and FFprobe"]
    fn estimated_or_open_ended_lengths_are_never_refused_as_short() {
        let ff = ffmpeg::locate().expect("these tests require FFmpeg and FFprobe");
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&out_dir).unwrap();

        // Quiet then loud: the bitrate of the start predicts 50 s for 40 s.
        let vbr = src.join("vbr.mp3");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=20",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=duration=20:amplitude=0.5",
                "-filter_complex",
                "[0][1]concat=n=2:v=0:a=1",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "0",
                "-write_xing",
                "0",
                path(&vbr),
            ],
        );
        // Silence then noise: estimated at many times its real 7 s.
        let raw_aac = src.join("raw.aac");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "anullsrc=duration=1:r=44100:cl=mono",
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=duration=6:r=44100",
                "-filter_complex",
                "[0][1]concat=n=2:v=0:a=1",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                path(&raw_aac),
            ],
        );
        // Two pictures, 4 s each: the last frame starts at 4 s, ends at 8 s.
        let slides = src.join("slides.mp4");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x90:rate=0.25:duration=8",
                "-c:v",
                "mpeg4",
                path(&slides),
            ],
        );
        // 3 s of picture and sound, a subtitle until 10 s, and no per-track
        // DURATION tags (renamed in place), so only the segment states 10 s.
        let srt = src.join("late.srt");
        std::fs::write(
            &srt,
            "1\n00:00:00,000 --> 00:00:01,000\nhi\n\n2\n00:00:09,000 --> 00:00:10,000\nbye\n",
        )
        .unwrap();
        let tagged = src.join("tagged.mkv");
        make(
            &ff,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x90:rate=25:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=3",
                "-i",
                path(&srt),
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "2",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-c:s",
                "srt",
                path(&tagged),
            ],
        );
        let mut bytes = std::fs::read(&tagged).unwrap();
        let mut renamed = 0;
        for i in 0..bytes.len().saturating_sub(8) {
            if &bytes[i..i + 8] == b"DURATION" {
                bytes[i] = b'X';
                renamed += 1;
            }
        }
        assert!(renamed >= 2, "the muxer wrote no DURATION tags");
        let untagged = src.join("untagged.mkv");
        std::fs::write(&untagged, bytes).unwrap();

        let cases: &[(&Path, &[&str])] = &[
            (&vbr, &["m4a"]),
            (&raw_aac, &["m4a"]),
            (&slides, &["mkv", "mp4", "webm", "gif"]),
            (&untagged, &["mp4", "webm"]),
        ];
        let mut refused = Vec::new();
        for (input, targets) in cases {
            for target in *targets {
                match convert(input, &out_dir, target) {
                    Ok(out) => assert!(out.is_file(), "{}", out.display()),
                    Err(e) => refused.push(format!("{} -> {target}: {e}", input.display())),
                }
            }
        }
        assert!(refused.is_empty(), "{refused:#?}");
    }
}
