//! HLS destination adapter.
//!
//! A destination branch receives the route's MPEG-TS program. This adapter demuxes it with
//! `parsebin`, re-parses every elementary stream and feeds `hlssink2`, which muxes the streams
//! again and cuts rolling `.ts` segments plus an `.m3u8` playlist into a local directory. The
//! control plane serves that directory over HTTP.
//!
//! `hlssink2` pads are requested only when `parsebin` actually exposes a stream of that kind, so
//! video-only and audio-only programs work. Requesting both pads up front would leave the muxer
//! waiting forever on the one that never receives data.

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use hydra_plan::{ErrorCode, HlsDestination};
use serde_json::json;
use thiserror::Error;

use super::element::{link_detail, make_named_element, runtime_detail, set_property};
use super::rtmp::{caps_for_pad, configure_parser, parser_for_caps, sanitize_gst_element_suffix};
use crate::output::StatsWriter;

/// Playlist file name inside a destination's directory. The control plane serves this name.
pub const PLAYLIST_FILE_NAME: &str = "index.m3u8";
const SEGMENT_PREFIX: &str = "segment";
const SEGMENT_EXTENSION: &str = ".ts";
/// Number of digits in the `%05d` segment counter. The control plane matches on this shape.
const SEGMENT_DIGITS: usize = 5;
const LOG_CATEGORY: &str = "hls_remux";

pub(crate) const DEFERRED_LINK_MAX_ATTEMPTS: u32 = 8;

#[derive(Debug, Error)]
#[error("{code}: {detail}")]
pub struct HlsSinkError {
    code: ErrorCode,
    detail: String,
}

impl HlsSinkError {
    fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    pub const fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamKind {
    Video,
    Audio,
}

impl StreamKind {
    fn from_caps_name(name: &str) -> Option<Self> {
        if name.starts_with("video/") {
            Some(Self::Video)
        } else if name.starts_with("audio/") {
            Some(Self::Audio)
        } else {
            None
        }
    }

    /// Both the `hlssink2` request-pad template and the queue name use this word.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }
}

/// Typed failures while linking one parsebin pad into `hlssink2`. Whether a failure is worth
/// retrying is a property of the variant, not of a message string.
#[derive(Debug, Error)]
enum LinkError {
    #[error("no caps on parsebin pad")]
    NoCaps,
    #[error("skipping non A/V parsebin pad caps: {caps_name}")]
    SkipNonAv { caps_name: String },
    #[error("a {} stream is already linked, ignoring the extra one", .0.as_str())]
    AlreadyLinked(StreamKind),
    #[error("{context}: {error:?}")]
    Link {
        context: &'static str,
        error: gst::PadLinkError,
    },
    #[error("{0}")]
    Other(String),
}

impl LinkError {
    const fn needs_caps_retry(&self) -> bool {
        matches!(self, Self::NoCaps)
    }

    /// Permanent failures never improve by waiting: extra streams and non A/V streams are
    /// skipped on purpose, anything else that is not a pad link problem is a broken element.
    const fn is_retryable(&self) -> bool {
        matches!(self, Self::NoCaps | Self::Link { .. })
    }

    const fn is_silent_skip(&self) -> bool {
        matches!(self, Self::SkipNonAv { .. } | Self::AlreadyLinked(_))
    }
}

/// Playlist path inside the destination directory.
pub fn playlist_location(config: &HlsDestination) -> String {
    Path::new(config.directory().as_str())
        .join(PLAYLIST_FILE_NAME)
        .to_string_lossy()
        .into_owned()
}

/// printf-style segment pattern handed to `hlssink2`.
pub fn segment_location(config: &HlsDestination) -> String {
    Path::new(config.directory().as_str())
        .join(format!(
            "{SEGMENT_PREFIX}%0{SEGMENT_DIGITS}d{SEGMENT_EXTENSION}"
        ))
        .to_string_lossy()
        .into_owned()
}

/// True for the files this adapter writes. Cleanup deletes only these names so that nothing else
/// in the directory is ever touched.
pub fn is_owned_output_file(name: &str) -> bool {
    // `index.m3u8.XXXXXX` is the temporary file left behind when a write was cut off.
    if name == PLAYLIST_FILE_NAME || name.starts_with(&format!("{PLAYLIST_FILE_NAME}.")) {
        return true;
    }
    name.strip_prefix(SEGMENT_PREFIX)
        .and_then(|rest| rest.strip_suffix(SEGMENT_EXTENSION))
        .is_some_and(|digits| {
            digits.len() >= SEGMENT_DIGITS && digits.chars().all(|c| c.is_ascii_digit())
        })
}

/// Creates the output directory and removes output left over from an earlier run.
///
/// A stale playlist would otherwise be served to players while the new run has not produced its
/// first segment yet, and old segments would be mixed up with new ones that reuse their names.
pub fn prepare_directory(config: &HlsDestination) -> Result<(), HlsSinkError> {
    let directory = Path::new(config.directory().as_str());
    fs::create_dir_all(directory).map_err(|error| {
        HlsSinkError::new(
            ErrorCode::RuntimeError,
            format!(
                "failed to create HLS output directory {}: {error}",
                directory.display()
            ),
        )
    })?;

    let entries = fs::read_dir(directory).map_err(|error| {
        HlsSinkError::new(
            ErrorCode::RuntimeError,
            format!(
                "failed to read HLS output directory {}: {error}",
                directory.display()
            ),
        )
    })?;
    for entry in entries.flatten() {
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        let owned = entry.file_name().to_str().is_some_and(is_owned_output_file);
        if is_file && owned {
            fs::remove_file(entry.path()).map_err(|error| {
                HlsSinkError::new(
                    ErrorCode::RuntimeError,
                    format!(
                        "failed to remove stale HLS file {}: {error}",
                        entry.path().display()
                    ),
                )
            })?;
        }
    }
    Ok(())
}

/// Applies the typed destination config onto an `hlssink2` element.
pub fn apply(element: &gst::Element, config: &HlsDestination) -> Result<(), (ErrorCode, String)> {
    set_property(element, "location", segment_location(config))?;
    set_property(element, "playlist-location", playlist_location(config))?;
    set_property(
        element,
        "target-duration",
        config.target_duration_secs().get(),
    )?;
    set_property(element, "playlist-length", config.playlist_length().get())?;
    set_property(element, "max-files", config.max_files())?;
    // With keyframe requests on, `hlssink2` cuts on the first keyframe at or after the target
    // duration, so the target is a minimum. With them off it cuts on the last keyframe before the
    // target would be exceeded, which gives segments shorter than configured (1 s segments for a
    // 2 s target on a 1 s GOP). Nothing upstream can answer a request, as the stream is only
    // remuxed here, so this still ends up on natural keyframes.
    set_property(element, "send-keyframe-requests", true)?;
    // The sink gets its first pad only after the stream was typefound. Without this the pending
    // preroll would hold up the state change of the whole route.
    set_property(element, "async-handling", true)?;
    Ok(())
}

/// Adds the HLS destination graph inside its endpoint bin:
/// `queue -> parsebin -> (parser -> queue) -> hlssink2`.
///
/// Pads towards `hlssink2` are linked later, from `parsebin`'s `pad-added` signal.
pub fn build_destination_contents(
    bin: &gst::Bin,
    queue: &gst::Element,
    config: &HlsDestination,
    writer: Arc<Mutex<Box<dyn StatsWriter>>>,
) -> Result<(), HlsSinkError> {
    prepare_directory(config)?;

    let suffix = sanitize_gst_element_suffix(bin.name().as_str());
    let parsebin = make_element(
        "parsebin",
        &element_name(&suffix, "parsebin"),
        "HLS destination parsebin",
    )?;
    let sink = make_element(
        "hlssink2",
        &element_name(&suffix, "hlssink"),
        "HLS destination sink",
    )?;
    apply(&sink, config).map_err(|(code, detail)| HlsSinkError::new(code, detail))?;

    bin.add_many([queue, &parsebin, &sink])
        .map_err(runtime_error)?;
    queue.link(&parsebin).map_err(link_error)?;
    connect_pad_added(bin, &parsebin, &sink, writer);
    Ok(())
}

fn connect_pad_added(
    bin: &gst::Bin,
    parsebin: &gst::Element,
    sink: &gst::Element,
    writer: Arc<Mutex<Box<dyn StatsWriter>>>,
) {
    let bin_weak = bin.downgrade();
    let sink_weak = sink.downgrade();
    parsebin.connect_pad_added(move |_parsebin, src_pad| {
        let (Some(bin), Some(sink)) = (bin_weak.upgrade(), sink_weak.upgrade()) else {
            return;
        };
        handle_pad_added(&bin, &sink, src_pad, &writer);
    });
}

fn handle_pad_added(
    bin: &gst::Bin,
    sink: &gst::Element,
    src_pad: &gst::Pad,
    writer: &Arc<Mutex<Box<dyn StatsWriter>>>,
) {
    if src_pad.is_linked() {
        return;
    }
    match try_link_pad(bin, sink, src_pad) {
        Ok(kind) => emit_log(
            writer,
            "INFO",
            &format!("hls remux linked {} stream", kind.as_str()),
        ),
        Err(error) if error.is_silent_skip() => {}
        Err(error) if error.needs_caps_retry() => {
            schedule_deferred_link(bin, sink, src_pad, writer.clone());
        }
        Err(error) if error.is_retryable() => {
            emit_log(
                writer,
                "WARN",
                &format!("hls remux link failed, will retry: {error}"),
            );
            schedule_deferred_link(bin, sink, src_pad, writer.clone());
        }
        Err(error) => emit_log(writer, "WARN", &format!("hls remux link failed: {error}")),
    }
}

/// Retries a link once `parsebin`'s pad has caps or data. The attempts are bounded so a pad that
/// can never be linked does not keep a probe alive for the lifetime of the route.
fn schedule_deferred_link(
    bin: &gst::Bin,
    sink: &gst::Element,
    src_pad: &gst::Pad,
    writer: Arc<Mutex<Box<dyn StatsWriter>>>,
) {
    let bin_weak = bin.downgrade();
    let sink_weak = sink.downgrade();
    let attempts = Arc::new(AtomicU32::new(0));
    let _ = src_pad.add_probe(
        gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER,
        move |pad, info| {
            if pad.is_linked() {
                return gst::PadProbeReturn::Remove;
            }
            let ready = pad.current_caps().is_some_and(|caps| !caps.is_empty())
                || info
                    .event()
                    .is_some_and(|event| event.type_() == gst::EventType::Caps)
                || info.buffer().is_some();
            if !ready {
                return gst::PadProbeReturn::Ok;
            }
            let (Some(bin), Some(sink)) = (bin_weak.upgrade(), sink_weak.upgrade()) else {
                return gst::PadProbeReturn::Remove;
            };
            match try_link_pad(&bin, &sink, pad) {
                Ok(kind) => {
                    emit_log(
                        &writer,
                        "INFO",
                        &format!("hls remux linked {} stream (deferred)", kind.as_str()),
                    );
                    gst::PadProbeReturn::Remove
                }
                Err(error) if error.is_silent_skip() => gst::PadProbeReturn::Remove,
                Err(error) if !error.is_retryable() => {
                    emit_log(
                        &writer,
                        "WARN",
                        &format!(
                            "hls remux deferred link gave up on pad {}: {error}",
                            pad.name()
                        ),
                    );
                    gst::PadProbeReturn::Remove
                }
                Err(error) => {
                    let attempt = attempts.fetch_add(1, Ordering::Relaxed) + 1;
                    if deferred_link_attempts_exhausted(attempt) {
                        emit_log(
                            &writer,
                            "WARN",
                            &format!(
                                "hls remux deferred link gave up on pad {} after {attempt} attempts: {error}",
                                pad.name()
                            ),
                        );
                        return gst::PadProbeReturn::Remove;
                    }
                    emit_log(
                        &writer,
                        "WARN",
                        &format!(
                            "hls remux deferred link failed on pad {} (attempt {attempt}/{DEFERRED_LINK_MAX_ATTEMPTS}), will retry: {error}",
                            pad.name()
                        ),
                    );
                    gst::PadProbeReturn::Ok
                }
            }
        },
    );
}

pub(crate) fn deferred_link_attempts_exhausted(attempt: u32) -> bool {
    attempt >= DEFERRED_LINK_MAX_ATTEMPTS
}

/// Links one `parsebin` pad: `pad -> [parser ->] queue -> hlssink2 request pad`.
///
/// The queue decouples `parsebin`'s single streaming thread from the muxer. Without it the thread
/// can block inside the muxer's aggregator waiting for the other stream's buffer, which it can
/// then never deliver.
fn try_link_pad(
    bin: &gst::Bin,
    sink: &gst::Element,
    src_pad: &gst::Pad,
) -> Result<StreamKind, LinkError> {
    if src_pad.is_linked() {
        return Err(LinkError::Other("pad is already linked".to_string()));
    }
    let caps = caps_for_pad(src_pad).ok_or(LinkError::NoCaps)?;
    let structure = caps.structure(0).ok_or(LinkError::NoCaps)?;
    let kind = StreamKind::from_caps_name(structure.name().as_str()).ok_or_else(|| {
        LinkError::SkipNonAv {
            caps_name: structure.name().to_string(),
        }
    })?;

    // `hlssink2` offers one pad per kind, so a second request means we already carry this kind.
    let sink_pad = sink
        .request_pad_simple(kind.as_str())
        .ok_or(LinkError::AlreadyLinked(kind))?;

    let suffix = sanitize_gst_element_suffix(bin.name().as_str());
    let queue = gst::ElementFactory::make("queue")
        .name(element_name(&suffix, &format!("{}_queue", kind.as_str())))
        .build()
        .map_err(|error| {
            sink.release_request_pad(&sink_pad);
            LinkError::Other(error.to_string())
        })?;
    queue.set_property("max-size-buffers", 200_u32);
    queue.set_property("max-size-bytes", 0_u32);
    queue.set_property("max-size-time", 0_u64);

    let parser = parser_for_caps(&caps);
    if let Some(parser) = parser.as_ref() {
        // Repeat codec config at every keyframe so each segment can be decoded on its own.
        configure_parser(parser);
    }

    // Everything below must leave the bin as it found it when a step fails, so that a later
    // retry is not short-circuited by a half-linked pad.
    let mut added = Vec::with_capacity(2);
    let rollback = |added: &[gst::Element]| {
        for element in added {
            let _ = element.set_state(gst::State::Null);
            let _ = bin.remove(element);
        }
        sink.release_request_pad(&sink_pad);
    };

    for element in std::iter::once(&queue).chain(parser.as_ref()) {
        if let Err(error) = bin.add(element) {
            rollback(&added);
            return Err(LinkError::Other(error.to_string()));
        }
        added.push(element.clone());
    }

    let linked = link_chain(src_pad, parser.as_ref(), &queue, &sink_pad);
    if let Err(error) = linked {
        rollback(&added);
        return Err(error);
    }

    // pad-added runs after the bin is already PLAYING, so the new elements must be brought up to
    // the parent's state by hand.
    for element in added.iter().rev() {
        if let Err(error) = element.sync_state_with_parent() {
            // Unlink first, so that the pad reads as unlinked again for a later retry. A missing
            // sink pad cannot happen after a successful link, so it is not worth failing over.
            if let Ok(first) = first_sink_pad(parser.as_ref(), &queue) {
                let _ = src_pad.unlink(&first);
            }
            rollback(&added);
            return Err(LinkError::Other(error.to_string()));
        }
    }
    Ok(kind)
}

fn first_sink_pad(
    parser: Option<&gst::Element>,
    queue: &gst::Element,
) -> Result<gst::Pad, LinkError> {
    parser
        .unwrap_or(queue)
        .static_pad("sink")
        .ok_or_else(|| LinkError::Other("element has no sink pad".to_string()))
}

fn link_chain(
    src_pad: &gst::Pad,
    parser: Option<&gst::Element>,
    queue: &gst::Element,
    sink_pad: &gst::Pad,
) -> Result<(), LinkError> {
    let queue_sink = static_pad(queue, "sink")?;
    let queue_src = static_pad(queue, "src")?;
    let link = |context: &'static str, from: &gst::Pad, to: &gst::Pad| {
        from.link(to)
            .map(|_| ())
            .map_err(|error| LinkError::Link { context, error })
    };

    match parser {
        Some(parser) => {
            let parser_sink = static_pad(parser, "sink")?;
            let parser_src = static_pad(parser, "src")?;
            link("failed to link parsebin to parser", src_pad, &parser_sink)?;
            if let Err(error) = link("failed to link parser to queue", &parser_src, &queue_sink) {
                let _ = src_pad.unlink(&parser_sink);
                return Err(error);
            }
            if let Err(error) = link("failed to link queue to hlssink2", &queue_src, sink_pad) {
                let _ = parser_src.unlink(&queue_sink);
                let _ = src_pad.unlink(&parser_sink);
                return Err(error);
            }
        }
        None => {
            link("failed to link parsebin to queue", src_pad, &queue_sink)?;
            if let Err(error) = link("failed to link queue to hlssink2", &queue_src, sink_pad) {
                let _ = src_pad.unlink(&queue_sink);
                return Err(error);
            }
        }
    }
    Ok(())
}

fn static_pad(element: &gst::Element, name: &str) -> Result<gst::Pad, LinkError> {
    element.static_pad(name).ok_or_else(|| {
        LinkError::Other(format!(
            "{} has no {name} pad",
            element.factory().map_or_else(
                || element.name().to_string(),
                |factory| factory.name().to_string()
            )
        ))
    })
}

fn make_element(factory: &str, name: &str, role: &str) -> Result<gst::Element, HlsSinkError> {
    make_named_element(factory, name, role)
        .map_err(|(code, detail)| HlsSinkError::new(code, detail))
}

fn runtime_error(error: impl fmt::Display) -> HlsSinkError {
    let (code, detail) = runtime_detail(error);
    HlsSinkError::new(code, detail)
}

fn link_error(error: impl fmt::Display) -> HlsSinkError {
    let (code, detail) = link_detail(error);
    HlsSinkError::new(code, detail)
}

fn element_name(suffix: &str, element: &str) -> String {
    format!("hls_out_{element}_{suffix}")
}

fn emit_log(writer: &Arc<Mutex<Box<dyn StatsWriter>>>, level: &str, message: &str) {
    let payload = json!({
        "event": "pipeline_log",
        "level": level,
        "category": LOG_CATEGORY,
        "element": "parsebin",
        "file": "native/crates/hydra-media/src/adapters/hls_sink.rs",
        "function": "link_pad",
        "message": message,
    })
    .to_string();
    if let Ok(mut guard) = writer.lock() {
        let _ = guard.send_message(&payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::DiscardWriter;
    use hydra_plan::{HlsOutputDir, HlsPlaylistLength, HlsSegmentSeconds};
    use std::sync::atomic::AtomicUsize;

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    fn writer() -> Arc<Mutex<Box<dyn StatsWriter>>> {
        Arc::new(Mutex::new(Box::new(DiscardWriter)))
    }

    /// A unique, not yet existing directory below the system temp dir.
    fn unique_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "hydra_hls_sink_test_{}_{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn config_in(directory: &Path) -> HlsDestination {
        HlsDestination::new(
            HlsOutputDir::new(directory.to_str().expect("utf-8 temp dir")).expect("directory"),
            HlsSegmentSeconds::new(2).expect("duration"),
            HlsPlaylistLength::new(6).expect("length"),
        )
    }

    #[test]
    fn only_files_written_by_this_adapter_are_owned() {
        for owned in [
            "index.m3u8",
            "index.m3u8.AB12cd",
            "segment00000.ts",
            "segment00042.ts",
            "segment123456.ts",
        ] {
            assert!(is_owned_output_file(owned), "{owned} should be owned");
        }
        for foreign in [
            "notes.txt",
            "segment.ts",
            "segment0001.ts",
            "segmentabcde.ts",
            "segment00000.mp4",
            "other.m3u8",
            "my-index.m3u8",
            ".segment00000.ts",
        ] {
            assert!(!is_owned_output_file(foreign), "{foreign} must be kept");
        }
    }

    #[test]
    fn locations_are_built_inside_the_destination_directory() {
        let config = config_in(Path::new("/tmp/hydra_srt/hls/abc"));
        assert_eq!(
            playlist_location(&config),
            "/tmp/hydra_srt/hls/abc/index.m3u8"
        );
        assert_eq!(
            segment_location(&config),
            "/tmp/hydra_srt/hls/abc/segment%05d.ts"
        );
    }

    #[test]
    fn prepare_directory_creates_it_and_removes_only_stale_output() {
        let directory = unique_dir();
        let config = config_in(&directory);

        prepare_directory(&config).expect("creates a missing directory");
        assert!(directory.is_dir());

        for name in [
            "index.m3u8",
            "segment00001.ts",
            "segment00002.ts",
            "keep.txt",
        ] {
            fs::write(directory.join(name), b"x").expect("write fixture file");
        }
        fs::create_dir(directory.join("segment00003.ts")).expect("a directory with a segment name");

        prepare_directory(&config).expect("cleans an existing directory");
        assert!(!directory.join("index.m3u8").exists());
        assert!(!directory.join("segment00001.ts").exists());
        assert!(!directory.join("segment00002.ts").exists());
        assert!(directory.join("keep.txt").exists(), "foreign files stay");
        assert!(
            directory.join("segment00003.ts").is_dir(),
            "only regular files are removed"
        );

        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn prepare_directory_reports_an_unusable_directory() {
        let directory = unique_dir();
        // A file where the directory should be makes create_dir_all fail on every platform.
        fs::write(&directory, b"not a directory").expect("write blocker file");
        let error = prepare_directory(&config_in(&directory)).expect_err("blocked path");
        assert_eq!(error.code(), ErrorCode::RuntimeError);
        assert!(error.detail().contains("HLS output directory"));
        let _ = fs::remove_file(&directory);
    }

    #[test]
    fn apply_sets_every_hlssink2_property_from_the_config() {
        let _ = gst::init();
        let element = gst::ElementFactory::make("hlssink2")
            .build()
            .expect("hlssink2 (gst-plugins-bad)");
        let config = config_in(Path::new("/tmp/hydra_srt/hls/abc"));
        apply(&element, &config).expect("hlssink2 accepts the typed config");

        assert_eq!(
            element.property::<String>("location"),
            "/tmp/hydra_srt/hls/abc/segment%05d.ts"
        );
        assert_eq!(
            element.property::<String>("playlist-location"),
            "/tmp/hydra_srt/hls/abc/index.m3u8"
        );
        assert_eq!(element.property::<u32>("target-duration"), 2);
        assert_eq!(element.property::<u32>("playlist-length"), 6);
        assert_eq!(
            element.property::<u32>("max-files"),
            6 + hydra_plan::HLS_SEGMENT_RETENTION_MARGIN
        );
        assert!(element.property::<bool>("send-keyframe-requests"));
        assert!(element.property::<bool>("async-handling"));
    }

    #[test]
    fn destination_contents_use_stable_names_and_request_no_pads_up_front() {
        let _ = gst::init();
        let directory = unique_dir();
        let bin = gst::Bin::with_name("dest_1_route-a");
        let queue = gst::ElementFactory::make("queue").build().expect("queue");

        build_destination_contents(&bin, &queue, &config_in(&directory), writer())
            .expect("destination contents");

        let parsebin = bin
            .by_name("hls_out_parsebin_dest_1_route_a")
            .expect("parsebin");
        let sink = bin
            .by_name("hls_out_hlssink_dest_1_route_a")
            .expect("hlssink2");
        assert!(queue.static_pad("src").expect("queue src").is_linked());
        assert!(parsebin
            .static_pad("sink")
            .expect("parsebin sink")
            .is_linked());
        assert!(
            sink.pads().is_empty(),
            "pads are requested only for streams that exist"
        );
        assert!(
            directory.is_dir(),
            "the output directory is prepared at build time"
        );

        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn link_errors_classify_retryability_by_variant() {
        assert!(LinkError::NoCaps.is_retryable());
        assert!(LinkError::NoCaps.needs_caps_retry());
        let link = LinkError::Link {
            context: "failed to link queue to hlssink2",
            error: gst::PadLinkError::Noformat,
        };
        assert!(link.is_retryable());
        assert!(!link.needs_caps_retry());
        assert!(!LinkError::Other("broken".to_string()).is_retryable());
        for skip in [
            LinkError::SkipNonAv {
                caps_name: "application/x-subtitle".to_string(),
            },
            LinkError::AlreadyLinked(StreamKind::Video),
        ] {
            assert!(skip.is_silent_skip());
            assert!(!skip.is_retryable());
        }
    }

    #[test]
    fn stream_kind_comes_from_the_caps_media_type() {
        assert_eq!(
            StreamKind::from_caps_name("video/x-h264"),
            Some(StreamKind::Video)
        );
        assert_eq!(
            StreamKind::from_caps_name("audio/mpeg"),
            Some(StreamKind::Audio)
        );
        assert_eq!(StreamKind::from_caps_name("application/x-id3"), None);
        assert_eq!(StreamKind::Video.as_str(), "video");
        assert_eq!(StreamKind::Audio.as_str(), "audio");
    }

    #[test]
    fn deferred_link_retries_are_bounded() {
        assert!(!deferred_link_attempts_exhausted(
            DEFERRED_LINK_MAX_ATTEMPTS - 1
        ));
        assert!(deferred_link_attempts_exhausted(DEFERRED_LINK_MAX_ATTEMPTS));
    }
}
