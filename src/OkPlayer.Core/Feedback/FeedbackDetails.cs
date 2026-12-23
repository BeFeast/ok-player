using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Feedback;

/// <summary>The details a report carries besides the viewer's own words. They are built from these arguments only,
/// so a file name, a path or an address has no way in.</summary>
public static class FeedbackDetails
{
    /// <summary>Public in the issue tracker.</summary>
    public static FeedbackMetadata Metadata(
        string version, string source, Version osVersion, Architecture architecture, string channel) => new(
        Version: OrUnknown(version), Build: OrUnknown(version), Source: OrUnknown(source),
        Os: "Windows", OsVersion: osVersion.ToString(),
        Arch: architecture switch
        {
            // The names the other platforms report.
            Architecture.X64 => "x86_64",
            Architecture.Arm64 => "aarch64",
            _ => architecture.ToString().ToLowerInvariant(),
        },
        Channel: OrUnknown(channel));

    /// <summary>Private, and sent only when the viewer agrees.</summary>
    /// <param name="width">The player's width in device-independent pixels.</param>
    public static FeedbackDiagnostics Diagnostics(
        bool hasMedia, bool loading, bool paused, bool fullscreen, double width, double height) => new(
        loading ? FeedbackPlayback.Loading
            : !hasMedia ? FeedbackPlayback.Idle
            : paused ? FeedbackPlayback.Paused
            : FeedbackPlayback.Playing,
        fullscreen, Pixels(width), Pixels(height));

    private static string OrUnknown(string value) => string.IsNullOrWhiteSpace(value) ? "unknown" : value;

    private static uint Pixels(double value) => double.IsFinite(value) && value > 0 ? (uint)value : 0;
}
