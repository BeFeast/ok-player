//! Playback-failure diagnostics shared by desktop shells.
//!
//! libmpv reports a compact numeric end-file error and emits the useful cause
//! through log-message event payloads. This module classifies those payloads so
//! shells can distinguish a missing system codec from a renderer/GPU failure
//! without parsing engine text themselves or issuing a blocking property read.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackFailureKind {
    MissingCodec,
    Renderer,
    Application,
    /// YouTube needs the player's own YouTube sign-in (#1117): the card
    /// offers "Sign in to YouTube".
    SignInRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecEnvironment {
    System,
    FedoraRpm,
    Flatpak,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackFailureDiagnostic {
    pub kind: PlaybackFailureKind,
    pub title: String,
    pub message: String,
    /// Short copyable reason. Raw engine logs are deliberately not exposed.
    pub detail: String,
}

impl PlaybackFailureDiagnostic {
    pub fn application(detail: impl Into<String>) -> Self {
        Self {
            kind: PlaybackFailureKind::Application,
            title: "Playback failed".to_owned(),
            message: "OK Player could not open this source. You can retry or choose another."
                .to_owned(),
            detail: detail.into(),
        }
    }

    pub fn software_renderer_unavailable(detail: impl Into<String>) -> Self {
        Self {
            kind: PlaybackFailureKind::Renderer,
            title: "Graphics access unavailable".to_owned(),
            message: "OK Player could not use its software video renderer. Check GPU/DRI access and restart the player."
                .to_owned(),
            detail: detail.into(),
        }
    }

    /// The no-DRI Flatpak fallback could not initialize or present. This is
    /// deliberately explicit about both the missing resource and the sandbox
    /// permission that restores the normal renderer.
    pub fn flatpak_dri_unavailable(detail: impl Into<String>) -> Self {
        Self {
            kind: PlaybackFailureKind::Renderer,
            title: "Graphics access unavailable".to_owned(),
            message: "OK Player could not start its software fallback because GPU/DRI access is unavailable. Grant the Flatpak --device=dri permission, then retry."
                .to_owned(),
            detail: detail.into(),
        }
    }
}

/// Classify a failed libmpv load from the error event and the warning/error log
/// payloads that preceded it for the same source.
pub fn diagnose_mpv_failure(
    error_code: i32,
    engine_messages: &[String],
    environment: CodecEnvironment,
) -> PlaybackFailureDiagnostic {
    let normalized = engine_messages
        .iter()
        .map(|message| message.to_ascii_lowercase())
        .collect::<Vec<_>>();

    if normalized.iter().any(|message| is_codec_failure(message)) {
        return missing_codec_diagnostic(environment, Some(error_code));
    }

    if normalized
        .iter()
        .any(|message| is_renderer_failure(message))
    {
        return PlaybackFailureDiagnostic {
            kind: PlaybackFailureKind::Renderer,
            title: "Video renderer unavailable".to_owned(),
            message: "OK Player could not initialize video output. Check the graphics driver and the current Wayland/X11 session, then retry."
                .to_owned(),
            detail: format!("Video output or GPU initialization failed (libmpv error {error_code})."),
        };
    }

    PlaybackFailureDiagnostic::application(format!("libmpv error {error_code}"))
}

/// Diagnose an EOF that still carried an active-stream decoder failure. mpv can
/// report this shape after `FileLoaded` when another stream kept the demuxer
/// alive, so the absence of `EndFileReason::Error` does not make the decoder
/// warning harmless. Benign EOF log traffic is ignored.
pub fn diagnose_mpv_eof(
    engine_messages: &[String],
    environment: CodecEnvironment,
) -> Option<PlaybackFailureDiagnostic> {
    engine_messages
        .iter()
        .map(|message| message.to_ascii_lowercase())
        .any(|message| is_codec_failure(&message))
        .then(|| {
            let mut diagnostic = missing_codec_diagnostic(environment, None);
            diagnostic.detail = match environment {
                CodecEnvironment::Flatpak => {
                    "libmpv reached EOF after reporting an unavailable Flatpak codec extension."
                        .to_owned()
                }
                _ => "libmpv reached EOF after reporting an unavailable system codec.".to_owned(),
            };
            diagnostic
        })
}

/// Diagnose a decoder warning as soon as libmpv emits it, so the user learns
/// what the engine complained about while it is still happening.
///
/// This is a runtime notice, not a verdict. A log line does not say which
/// stream it belongs to, so a caller must not stop playback on the strength of
/// it; `diagnose_mpv_eof` is the path that runs once libmpv has confirmed the
/// file did not play.
pub fn diagnose_mpv_runtime(
    engine_messages: &[String],
    environment: CodecEnvironment,
) -> Option<PlaybackFailureDiagnostic> {
    engine_messages
        .iter()
        .map(|message| message.to_ascii_lowercase())
        .any(|message| is_runtime_codec_failure(&message))
        .then(|| missing_codec_diagnostic(environment, None))
}

/// Lightweight semantic filter used by engine wrappers before they enqueue a
/// runtime decoder-warning event. The user-facing diagnosis remains in this
/// module so shells never parse libmpv log text.
pub fn is_mpv_codec_failure(message: &str) -> bool {
    is_runtime_codec_failure(&message.to_ascii_lowercase())
}

/// The HTTP status a stream host refused libmpv with (403, 410 or 429), read
/// from the log lines libmpv reported for the source. A resolved stream that a
/// host refuses this way is worth resolving again; any other failure is not.
#[must_use]
pub fn mpv_stream_refusal(engine_messages: &[String]) -> Option<u16> {
    engine_messages.iter().find_map(|message| {
        let message = message.to_ascii_lowercase();
        let (_, rest) = message.split_once("http error ")?;
        let status: u16 = rest
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?;
        matches!(status, 403 | 410 | 429).then_some(status)
    })
}

/// libmpv could not open an external file it was given with the source, such
/// as the separate audio stream of a resolved page. The source itself goes on
/// playing without it, so no `EndFile` reports this.
#[must_use]
pub fn is_mpv_external_file_failure(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("can not open external file")
}

/// libmpv probes hardware decoders before falling back to software, and a
/// failed probe is logged with the same wording as a genuinely missing codec.
/// Reporting one of those would accuse a file that plays perfectly on the
/// software decoder, so the runtime (pre-EOF) path ignores any message that
/// names a hardware decoder. `diagnose_mpv_eof` deliberately does not apply
/// this filter: by then libmpv has confirmed the file did not play.
///
/// The filter narrows one known false-positive class; it does not make the
/// runtime classification exact. A software decoder failure on a stream that is
/// not the selected one still matches, because a log line alone does not say
/// which stream it belongs to. That residue is why the runtime path only
/// produces a diagnostic and never stops playback.
fn is_runtime_codec_failure(message: &str) -> bool {
    is_codec_failure(message) && !names_a_hardware_decoder(message)
}

fn names_a_hardware_decoder(message: &str) -> bool {
    [
        "hwdec",
        "vaapi",
        "vdpau",
        "nvdec",
        "cuda",
        "d3d11",
        "dxva",
        "videotoolbox",
        "v4l2m2m",
        "rkmpp",
        "mediacodec",
        "drm_prime",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn missing_codec_diagnostic(
    environment: CodecEnvironment,
    error_code: Option<i32>,
) -> PlaybackFailureDiagnostic {
    let message = match environment {
        CodecEnvironment::FedoraRpm => {
            "The system codec needed by this file is unavailable. OK Player uses Fedora's system mpv/FFmpeg libraries. Optionally follow RPM Fusion's official setup instructions to add broader codec support; OK Player will not enable third-party repositories for you."
        }
        CodecEnvironment::Flatpak => {
            "This Flatpak runtime does not include the codec needed by this file. Install the matching org.freedesktop.Platform.codecs-extra extension, then retry."
        }
        CodecEnvironment::System => {
            "The system mpv/FFmpeg installation does not provide the codec needed by this file. Install codec support through your operating system, then retry."
        }
    };
    let detail = match (environment, error_code) {
        (CodecEnvironment::Flatpak, Some(error_code)) => {
            format!("Required Flatpak codec extension is unavailable (libmpv error {error_code}).")
        }
        (CodecEnvironment::Flatpak, None) => {
            "Required Flatpak codec extension is unavailable.".to_owned()
        }
        (_, Some(error_code)) => {
            format!("Required system codec is unavailable (libmpv error {error_code}).")
        }
        (_, None) => "Required system codec is unavailable.".to_owned(),
    };
    PlaybackFailureDiagnostic {
        kind: PlaybackFailureKind::MissingCodec,
        title: "Codec unavailable".to_owned(),
        message: message.to_owned(),
        detail,
    }
}

fn is_codec_failure(message: &str) -> bool {
    [
        "codec not found",
        "decoder not found",
        "failed to find a decoder",
        "no decoder for",
        "no decoder found",
        "unsupported codec",
        "could not open codec",
        "failed to open codec",
        "could not initialize decoder",
        "failed to initialize a decoder",
        "failed to initialize decoder",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn is_renderer_failure(message: &str) -> bool {
    [
        "failed initializing any suitable gpu context",
        "failed to initialize a gpu context",
        "failed to create rendering context",
        "could not create rendering context",
        "could not initialize video output",
        "failed to initialize video output",
        "video output init failed",
        "no video output",
        "vo/gpu: failed",
        "libplacebo: failed",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_stream_refusal_is_read_from_the_libmpv_log() {
        assert_eq!(
            mpv_stream_refusal(&messages(&["ffmpeg: https: HTTP error 403 Forbidden"])),
            Some(403)
        );
        assert_eq!(
            mpv_stream_refusal(&messages(&[
                "vd: x",
                "ffmpeg: https: HTTP error 429 Too Many Requests"
            ])),
            Some(429)
        );
        assert_eq!(
            mpv_stream_refusal(&messages(&["stream: HTTP error 410 Gone"])),
            Some(410)
        );
        assert_eq!(
            mpv_stream_refusal(&messages(&["stream: HTTP error 404"])),
            None
        );
        assert_eq!(mpv_stream_refusal(&messages(&["Loading failed."])), None);
    }

    #[test]
    fn an_external_file_failure_is_recognised() {
        assert!(is_mpv_external_file_failure(
            "cplayer: Can not open external file https://example.invalid/videoplayback?itag=251."
        ));
        assert!(!is_mpv_external_file_failure(
            "cplayer: Setting option 'audio-files-append'"
        ));
    }
    use super::*;

    fn messages(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn missing_decoder_gets_optional_fedora_remediation() {
        let diagnostic = diagnose_mpv_failure(
            -13,
            &messages(&["[ffmpeg/video] Decoder not found for codec hevc"]),
            CodecEnvironment::FedoraRpm,
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::MissingCodec);
        assert_eq!(diagnostic.title, "Codec unavailable");
        assert!(diagnostic.message.contains("RPM Fusion"));
        assert!(diagnostic.message.contains("Optionally"));
        assert!(diagnostic.message.contains("will not enable"));
        assert!(!diagnostic.detail.contains("ffmpeg/video"));
    }

    #[test]
    fn non_fedora_codec_message_does_not_recommend_a_specific_repository() {
        let diagnostic = diagnose_mpv_failure(
            -13,
            &messages(&["Failed to initialize a decoder for stream 0"]),
            CodecEnvironment::System,
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::MissingCodec);
        assert!(!diagnostic.message.contains("RPM Fusion"));
    }

    #[test]
    fn gpu_initialization_is_not_reported_as_a_codec_problem() {
        let diagnostic = diagnose_mpv_failure(
            -12,
            &messages(&["vo/gpu: Failed initializing any suitable GPU context"]),
            CodecEnvironment::FedoraRpm,
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::Renderer);
        assert_eq!(diagnostic.title, "Video renderer unavailable");
        assert!(!diagnostic.message.contains("RPM Fusion"));
    }

    #[test]
    fn unknown_failure_stays_a_generic_application_error() {
        let diagnostic = diagnose_mpv_failure(
            -13,
            &messages(&["stream: HTTP error 404"]),
            CodecEnvironment::FedoraRpm,
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::Application);
        assert_eq!(diagnostic.title, "Playback failed");
        assert_eq!(diagnostic.detail, "libmpv error -13");
    }

    #[test]
    fn codec_classification_wins_when_renderer_noise_is_also_present() {
        let diagnostic = diagnose_mpv_failure(
            -13,
            &messages(&[
                "vo/gpu: Failed to create rendering context",
                "ad: Could not open codec",
            ]),
            CodecEnvironment::FedoraRpm,
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::MissingCodec);
    }

    #[test]
    fn decoder_failure_at_eof_remains_a_codec_diagnostic() {
        let diagnostic = diagnose_mpv_eof(
            &messages(&["[ffmpeg/video] Decoder not found for codec hevc"]),
            CodecEnvironment::FedoraRpm,
        )
        .expect("decoder failure must not be discarded just because mpv reported EOF");

        assert_eq!(diagnostic.kind, PlaybackFailureKind::MissingCodec);
        assert!(diagnostic.message.contains("RPM Fusion"));
        assert_eq!(
            diagnostic.detail,
            "libmpv reached EOF after reporting an unavailable system codec."
        );
    }

    #[test]
    fn benign_eof_logs_do_not_become_failures() {
        assert!(
            diagnose_mpv_eof(
                &messages(&["cplayer: finished playback"]),
                CodecEnvironment::FedoraRpm,
            )
            .is_none()
        );
    }

    #[test]
    fn flatpak_runtime_decoder_failure_names_the_codec_extension() {
        let diagnostic = diagnose_mpv_runtime(
            &messages(&["vd: Failed to initialize a decoder for codec h264"]),
            CodecEnvironment::Flatpak,
        )
        .expect("decoder warning should be diagnosed immediately");

        assert_eq!(diagnostic.kind, PlaybackFailureKind::MissingCodec);
        assert!(diagnostic.message.contains("codecs-extra"));
        assert_eq!(
            diagnostic.detail,
            "Required Flatpak codec extension is unavailable."
        );
    }

    #[test]
    fn hardware_decoder_probe_is_not_diagnosed_during_playback() {
        // libmpv logs this and then falls back to software decoding, so the
        // file plays. Reporting it would accuse media that is fine.
        for message in [
            "vd: Could not open codec. (hwdec=vaapi-copy)",
            "vd: Failed to initialize a decoder for codec h264 using hwdec nvdec",
        ] {
            assert!(
                diagnose_mpv_runtime(&messages(&[message]), CodecEnvironment::Flatpak).is_none(),
                "{message}"
            );
            assert!(!is_mpv_codec_failure(message), "{message}");
        }
    }

    #[test]
    fn hardware_decoder_probe_is_still_diagnosed_at_end_of_file() {
        // At EOF libmpv has confirmed the file did not play, so the same text
        // is evidence rather than a guess.
        assert!(
            diagnose_mpv_eof(
                &messages(&["vd: Could not open codec. (hwdec=vaapi-copy)"]),
                CodecEnvironment::Flatpak,
            )
            .is_some()
        );
    }

    #[test]
    fn software_decoder_failure_is_still_diagnosed_during_playback() {
        assert!(is_mpv_codec_failure(
            "vd: Failed to initialize a decoder for codec h264"
        ));
    }

    #[test]
    fn benign_runtime_message_is_not_diagnosed() {
        assert!(
            diagnose_mpv_runtime(
                &messages(&["ao/pipewire: underrun recovered"]),
                CodecEnvironment::Flatpak,
            )
            .is_none()
        );
    }

    #[test]
    fn flatpak_dri_failure_names_the_missing_access_and_permission() {
        let diagnostic = PlaybackFailureDiagnostic::flatpak_dri_unavailable(
            "libmpv software render context initialization failed",
        );

        assert_eq!(diagnostic.kind, PlaybackFailureKind::Renderer);
        assert_eq!(diagnostic.title, "Graphics access unavailable");
        assert!(diagnostic.message.contains("GPU/DRI"));
        assert!(diagnostic.message.contains("--device=dri"));
        assert_eq!(
            diagnostic.detail,
            "libmpv software render context initialization failed"
        );
    }
}
