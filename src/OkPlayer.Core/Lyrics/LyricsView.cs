namespace OkPlayer.Core.Lyrics;

public enum LyricsState
{
    /// <summary>Looking on this PC: next to the song, and among the answers kept from before.</summary>
    Loading,
    /// <summary>Asking LRCLIB, because the viewer pressed the button.</summary>
    Searching,
    Synced,
    Plain,
    Instrumental,
    /// <summary>Nothing on this PC, and LRCLIB was not asked.</summary>
    Missing,
    /// <summary>There is an .lrc file, but it cannot be read.</summary>
    Invalid,
    /// <summary>LRCLIB answered that it has none.</summary>
    NotFound,
    /// <summary>LRCLIB did not answer.</summary>
    Failed,
}

/// <summary>The one button of the panel while there are no lyrics.</summary>
public enum LyricsAction { None, LookUp, TryAgain, Cancel }

/// <summary>Where a sheet came from.</summary>
public enum LyricsOrigin { None, File, Cache, LrcLib, Karaoke }

/// <summary>What the lyrics panel shows. The words are those of <c>okp-core</c> (<c>lrclib.rs</c>, <c>lyrics.rs</c>),
/// so the panel reads the same on every platform.</summary>
public sealed record LyricsView(
    LyricsState State, LyricsOrigin Origin, LrcDocument Sheet, string? Message, string? Detail, LyricsAction Action)
{
    public bool HasSheet => State is LyricsState.Synced or LyricsState.Plain;

    public bool IsBusy => State is LyricsState.Loading or LyricsState.Searching;

    public string Header => State == LyricsState.Plain ? "LYRICS · NOT SYNCED" : "LYRICS";

    /// <summary>Says which lyrics are not from a file of the viewer.</summary>
    public string? Badge => (HasSheet || State == LyricsState.Instrumental) ? Origin switch
    {
        LyricsOrigin.Cache => "CACHED",
        LyricsOrigin.LrcLib => "LRCLIB",
        LyricsOrigin.Karaoke => "KARAOKE",
        _ => null,
    } : null;

    public string? ActionText => Action switch
    {
        LyricsAction.LookUp => "Look up online",
        LyricsAction.TryAgain => "Try again",
        LyricsAction.Cancel => "Cancel",
        _ => null,
    };
}

/// <summary>What looking has come to, before the private session and the tags decide what is offered.</summary>
/// <param name="Text">The sheet as LRCLIB sent it, to keep.</param>
internal sealed record LyricsResult(
    LyricsState State, LyricsOrigin Origin, LrcDocument Sheet, string? Message, string? Detail, string? Text = null)
{
    public static readonly LyricsResult Missing = Without(LyricsState.Missing, "No lyrics found for this track", null);
    public static readonly LyricsResult Cancelled = Without(LyricsState.Missing,
        "Lyrics lookup cancelled", "You can search LRCLIB again anytime.");
    public static readonly LyricsResult Invalid = Without(LyricsState.Invalid,
        "Local lyrics file could not be read", "Check that the sidecar .lrc file contains valid UTF-8 lyrics.");
    public static readonly LyricsResult NotFound = Without(LyricsState.NotFound,
        "No lyrics found on LRCLIB", "No matching lyrics were returned for this track's metadata.");
    public static readonly LyricsResult TimedOut = Without(LyricsState.Failed,
        "Lyrics lookup timed out", "LRCLIB did not respond in time. Try again.");
    public static readonly LyricsResult Failed = Without(LyricsState.Failed,
        "Online lyrics lookup failed", "Could not reach LRCLIB. Try again later.");

    public static LyricsResult Instrumental(LyricsOrigin origin) => new(LyricsState.Instrumental, origin,
        LrcDocument.Empty, "Instrumental track", "LRCLIB marks this track as instrumental.");

    /// <summary>Null when the text has no lyrics in it.</summary>
    public static LyricsResult? FromText(string? text, LyricsOrigin origin)
    {
        LrcDocument sheet = Lrc.Parse(text);
        return sheet.IsEmpty ? null
            : new(sheet.HasTimings ? LyricsState.Synced : LyricsState.Plain, origin, sheet, null, null, text);
    }

    private static LyricsResult Without(LyricsState state, string message, string? detail)
        => new(state, LyricsOrigin.None, LrcDocument.Empty, message, detail);
}

public static class LyricsText
{
    /// <summary>The line as it is shown. A line without words is a pause in the singing.</summary>
    public static string Of(LrcLine line) => IsPause(line) ? "♪" : line.Text;

    public static bool IsPause(LrcLine line) => string.IsNullOrWhiteSpace(line.Text);
}
