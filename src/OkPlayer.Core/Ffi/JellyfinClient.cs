using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The core's answer to a <see cref="JellyfinClient"/> request. It may hold a credential or a
/// playback address, so never log it.</summary>
/// <param name="Body">The whole reply; its fields depend on the action.</param>
/// <param name="Error">Set when the action failed: a message for the viewer.</param>
/// <param name="Expired">The viewer has to sign in again.</param>
/// <param name="ServerChanged">The saved address now belongs to another server.</param>
public sealed record JellyfinReply(JsonElement Body, string? Error, bool Expired, bool ServerChanged)
{
    /// <summary>The number the request has to carry when it is sent, after <see cref="JellyfinClient.Ahead"/>.</summary>
    public ulong? Ask =>
        Body.ValueKind == JsonValueKind.Object && Body.TryGetProperty("ask", out var ask) ? ask.GetUInt64() : null;

    /// <summary>Names no value, so a stray log line cannot leak one.</summary>
    public override string ToString() => $"{nameof(JellyfinReply)} {{ Failed = {Error is not null}, Expired = {Expired} }}";
}

/// <summary>
/// One window's Jellyfin session (<c>okp_core::jellyfin</c>): catalogue, sign-in and playback requests, kept
/// in memory. Requests on one client wait for each other, as the ABI requires.
/// </summary>
public sealed class JellyfinClient : IDisposable
{
    private readonly JellyfinHandle _handle;
    private readonly Lock _gate = new();

    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public JellyfinClient()
    {
        OkpCore.EnsureLoaded();
        _handle = NativeMethods.okp_jellyfin_new();
    }

    /// <summary>For <see cref="Session.SetJellyfin"/>, which may overlap a request.</summary>
    internal JellyfinHandle Handle => _handle;

    /// <summary>Carry out one action and wait for the server, so stay off the UI thread. A failure is part
    /// of the reply: see <see cref="JellyfinReply.Error"/>.</summary>
    /// <param name="request">A JSON object with an <c>action</c> and its fields, as
    /// <c>okp_core::jellyfin</c> defines them. Never log it.</param>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public unsafe JellyfinReply Request(string request)
    {
        fixed (byte* json = Utf8Text.Encode(request, nameof(request)))
        {
            string text;
            lock (_gate)
            {
                using var reply = NativeMethods.okp_jellyfin_request(_handle, json);
                text = reply.Read();
            }
            return Reply(text);
        }
    }

    /// <summary>Every request comes here first, one after another in the order they are made. The core writes the place in a
    /// film now, whatever the request that runs waits for. It waits for the disk, so stay off the UI thread.</summary>
    /// <returns>Null: <see cref="Request"/> takes it unchanged. With <see cref="JellyfinReply.Ask"/>, it takes it with that
    /// number. Otherwise this is the answer and nothing is left to request.</returns>
    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public unsafe JellyfinReply? Ahead(string request)
    {
        fixed (byte* json = Utf8Text.Encode(request, nameof(request)))
        {
            // Not under the lock of Request, which is held while the server is asked.
            using var reply = NativeMethods.okp_jellyfin_ahead(_handle, json);
            return reply.IsInvalid ? null : Reply(reply.Read());
        }
    }

    private static JellyfinReply Reply(string text)
    {
        var body = CoreJson.Decode(text, JellyfinJson.Default.JsonElement);
        if (body.ValueKind != JsonValueKind.Object)
            throw CoreJson.Unreadable();
        var failure = CoreJson.Decode(body, JellyfinJson.Default.JellyfinFailure);
        return new JellyfinReply(body, failure.Error, failure.Expired, failure.ServerChanged);
    }

    /// <summary>What happens to a film whose place may have to stay out of the history. It belongs to the process and
    /// not to one client, and waits for no request, so it is safe on the UI thread.</summary>
    /// <param name="filmEvent">A JSON object with an <c>event</c>, as <c>okp_core::jellyfin::film_event</c> defines
    /// it. Never log it.</param>
    /// <returns>What the core answers. False when it cannot be used: then no client keeps places either.</returns>
    public static unsafe bool FilmEvent(string filmEvent)
    {
        try
        {
            OkpCore.EnsureLoaded();
        }
        catch (OkpCoreException)
        {
            return false;
        }
        fixed (byte* json = Utf8Text.Encode(filmEvent, nameof(filmEvent)))
            return NativeMethods.okp_jellyfin_film_event(json);
    }

    /// <summary>Whether a song that the core gave a location opens no more. It waits for no request, so it is safe on the UI
    /// thread.</summary>
    /// <param name="stream">The location. Never log it.</param>
    public static unsafe bool SongWithdrawn(string stream)
    {
        OkpCore.EnsureLoaded();
        fixed (byte* location = Utf8Text.Encode(stream, nameof(stream)))
            return NativeMethods.okp_jellyfin_song_withdrawn(location);
    }

    /// <summary>Stop progress reports for what is playing now. Does not wait for a running request, so it is
    /// safe on the UI thread, and does not change the saved consent.</summary>
    public void CancelReports() => NativeMethods.okp_jellyfin_cancel_reports(_handle);

    /// <summary>Forget the session locally; request <c>logout</c> first to sign out on the server. A request
    /// still running finishes before the core frees the session.</summary>
    public void Dispose() => _handle.Dispose();
}

internal sealed record JellyfinFailure(string? Error = null, bool Expired = false, bool ServerChanged = false);

/// <summary>An external text track.</summary>
/// <param name="Language">Two or three letters, or <c>und</c>.</param>
public sealed record JellyfinSubtitleTrack(int Index, string Language, bool Forced = false, bool HearingImpaired = false)
{
    // The same edition can have several files in one language. Never identify them by
    // the order in which they happened to arrive at the engine.
    [JsonIgnore] internal string? Identity { get; init; }
    [JsonIgnore] public string Key => Identity ?? string.Empty;

    [JsonIgnore] public string EngineTitle => Key + "|" + Label;
    [JsonIgnore] public string Label => (Language switch
    {
        "rus" or "ru" => "Русский", "heb" or "he" => "עברית", "eng" or "en" => "English",
        "deu" or "ger" or "de" => "German", "fra" or "fre" or "fr" => "French",
        "spa" or "es" => "Spanish", "ita" or "it" => "Italian", "jpn" or "ja" => "Japanese",
        "und" => $"Track {Index}", _ => Language.ToUpperInvariant(),
    }) + " · Jellyfin" + (Forced ? " · Forced" : "") + (HearingImpaired ? " · SDH" : "");
}

public sealed record FilmActor(string Name, string? Role = null);

public sealed record FilmChapter(string Name, double StartSeconds);

public sealed record FilmTitle(string Title, long? Year = null);

/// <summary>What In Focus shows about a film.</summary>
/// <param name="OtherMovies">Titles in the library with the selected actor.</param>
/// <param name="VerifiedScenes">The file is the edit <see cref="ReferenceFilm.SceneAt"/> describes.</param>
/// <param name="Local">Read from a local file rather than a server.</param>
public sealed record FilmDetails(
    string Title, IReadOnlyList<FilmActor> Cast, IReadOnlyList<FilmChapter> Chapters,
    IReadOnlyList<FilmTitle> OtherMovies, bool VerifiedScenes = false, bool Local = false);

public enum JellyfinPeopleState
{
    [JsonStringEnumMemberName("ready")] Ready,
    [JsonStringEnumMemberName("preparing")] Preparing,
    [JsonStringEnumMemberName("offline")] Offline,
}

/// <param name="Visible">Positions in <see cref="FilmDetails.Cast"/>.</param>
public sealed record JellyfinPeople(IReadOnlyList<int> Visible, JellyfinPeopleState State);

/// <summary>
/// Details of what a <see cref="JellyfinClient"/> has open, found by its location: a stream address, or the
/// key of a film page. The location grants access, so never log it. A null result means the location is not
/// open (any more) or the server has nothing to show. All but <see cref="PeopleAt"/> may wait for the server,
/// so stay off the UI thread.
/// </summary>
public static class JellyfinMedia
{
    public const int FrameWidth = 160;
    public const int FrameHeight = 90;

    /// <summary>The external text tracks of an open stream.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe IReadOnlyList<JellyfinSubtitleTrack>? SubtitleTracks(string location)
    {
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_subtitles(text, -1);
            return reply.IsInvalid ? null
                : CoreJson.Decode(reply.Read(), JellyfinJson.Default.JellyfinSubtitleTracks).Identified();
        }
    }

    /// <summary>The SRT text of one of <see cref="SubtitleTracks"/>.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe string? Subtitle(string location, int index)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_subtitles(text, index);
            return reply.IsInvalid ? null
                : CoreJson.Decode(reply.Read(), JellyfinJson.Default.JellyfinSubtitleText).Srt;
        }
    }

    /// <summary>ASS with its layout intact, or the SRT that the server supplies for a text track.</summary>
    public static unsafe string? SubtitleAsWritten(string location, int index)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_subtitle_as_written(text, index);
            if (reply.IsInvalid)
                return null;
            var file = CoreJson.Decode(reply.Read(), JellyfinJson.Default.JellyfinSubtitleFile);
            return file.Ass ?? file.Srt;
        }
    }

    /// <summary>Cast and chapters, with the other films of one actor when asked.</summary>
    /// <param name="actor">A position in the cast.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe FilmDetails? Details(string location, int? actor = null)
    {
        if (actor is { } position)
            ArgumentOutOfRangeException.ThrowIfNegative(position, nameof(actor));
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_focus(text, actor ?? -1);
            return reply.IsInvalid ? null : CoreJson.Decode(reply.Read(), JellyfinJson.Default.FilmDetails);
        }
    }

    /// <summary>A JPEG of one actor. <see cref="Details"/> has to have returned the cast before.</summary>
    /// <param name="actor">A position in the cast; on a film page the crew follows it.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe byte[]? Portrait(string location, int actor)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(actor);
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_focus_portrait(text, actor);
            if (reply.IsInvalid)
                return null;
            try
            {
                return Convert.FromBase64String(reply.Read());
            }
            catch (FormatException e)
            {
                throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned a damaged image.", e);
            }
        }
    }

    /// <summary>The first preview frame of a chapter: <see cref="FrameWidth"/> by <see cref="FrameHeight"/>
    /// pixels, four bytes each in the order B, G, R, unused.</summary>
    /// <param name="start">Seconds.</param>
    /// <param name="end">Seconds, or null when unknown.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe byte[]? ChapterFrame(string location, double start, double? end = null)
    {
        if (!double.IsFinite(start) || start < 0)
            throw new ArgumentOutOfRangeException(nameof(start), start, null);
        // The ABI reads an end of 0 as unknown.
        if (end is { } limit && !(double.IsFinite(limit) && limit > start))
            throw new ArgumentOutOfRangeException(nameof(end), end, null);

        var frame = new byte[FrameWidth * FrameHeight * 4];
        fixed (byte* text = Location(location), pixels = frame)
            return NativeMethods.okp_jellyfin_chapter_frame(text, start, end ?? 0, pixels, (nuint)frame.Length)
                ? frame : null;
    }

    /// <summary>Who is on screen in an open stream. Reads memory only. Always null from a core built without
    /// the <c>faces</c> feature, which only the macOS build has.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe JellyfinPeople? PeopleAt(string location, double seconds)
    {
        fixed (byte* text = Location(location))
        {
            using var reply = NativeMethods.okp_jellyfin_people(text, seconds);
            return reply.IsInvalid ? null : CoreJson.Decode(reply.Read(), JellyfinJson.Default.JellyfinPeople);
        }
    }

    private static byte[] Location(string location)
    {
        var text = Utf8Text.Encode(location, nameof(location));
        OkpCore.EnsureLoaded();
        return text;
    }
}

/// <param name="Visible">Who is on screen, as "actor · role".</param>
/// <param name="Source">Where the fact comes from.</param>
public sealed record SceneNotes(
    IReadOnlyList<string> Visible, string? Music = null, string? Fact = null, string? Source = null);

/// <summary>The one film edit whose scenes the core knows by heart.</summary>
public static class ReferenceFilm
{
    /// <summary>The film's details if the local file is that edit, otherwise null. Reads the file, so stay
    /// off the UI thread.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe FilmDetails? Identify(string path)
    {
        fixed (byte* text = Utf8Text.Encode(path, nameof(path)))
        {
            OkpCore.EnsureLoaded();
            using var reply = NativeMethods.okp_local_scene_movie(text);
            return reply.IsInvalid ? null : CoreJson.Decode(reply.Read(), JellyfinJson.Default.FilmDetails);
        }
    }

    /// <summary>What happens at this moment, or null when nothing is noted. Only meaningful for a film with
    /// <see cref="FilmDetails.VerifiedScenes"/>.</summary>
    /// <param name="originalAudio">Whether the original soundtrack plays; otherwise its music is left out.</param>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static SceneNotes? SceneAt(double seconds, bool originalAudio)
    {
        OkpCore.EnsureLoaded();
        using var reply = NativeMethods.okp_reference_scene_at(seconds, originalAudio);
        return reply.IsInvalid ? null : CoreJson.Decode(reply.Read(), JellyfinJson.Default.SceneNotes);
    }
}

internal sealed record JellyfinSubtitleTracks(IReadOnlyList<JellyfinSubtitleTrack> Tracks, string? Item = null, string? Edition = null)
{
    public IReadOnlyList<JellyfinSubtitleTrack> Identified() =>
        [.. Tracks.Select(track => track with { Identity = $"jellyfin-subtitle:{Item}:{Edition}:{track.Index}" })];
}

internal sealed record JellyfinSubtitleText(string Srt);

internal sealed record JellyfinSubtitleFile(string? Ass = null, string? Srt = null);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    UseStringEnumConverter = true,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true)]
[JsonSerializable(typeof(JsonElement))]
[JsonSerializable(typeof(JellyfinFailure))]
[JsonSerializable(typeof(JellyfinSubtitleTracks))]
[JsonSerializable(typeof(JellyfinSubtitleText))]
[JsonSerializable(typeof(JellyfinSubtitleFile))]
[JsonSerializable(typeof(FilmDetails))]
[JsonSerializable(typeof(JellyfinPeople))]
[JsonSerializable(typeof(SceneNotes))]
internal sealed partial class JellyfinJson : JsonSerializerContext;
