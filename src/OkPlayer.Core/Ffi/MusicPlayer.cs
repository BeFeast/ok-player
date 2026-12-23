using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

public enum MusicQueueEdit
{
    PlayNext,
    MoveToEnd,
    Remove,
}

/// <summary>Where an album plays. Songs are numbered by their place in the album.</summary>
/// <param name="Next">The song to <see cref="MusicPlayer.Append"/> now; null when none is needed yet.</param>
/// <param name="Prepared">The song that is appended and plays next.</param>
/// <param name="Position">Seconds, once the song plays.</param>
/// <param name="Finished">The last song has ended.</param>
/// <param name="Order">The songs in playing order. Only after an edit or a pause.</param>
public sealed record MusicState(
    int Index, int? Next, int? Prepared, double? Position, bool Paused, string? Codec,
    bool Finished, bool Failed, IReadOnlyList<int>? Order);

/// <summary>The core or the audio engine did not carry out a music request.</summary>
public sealed class MusicException() : Exception("The music player did not carry out the request.");

/// <summary>
/// Plays one album from Jellyfin, next to the regular session (<c>okp_mpv::AlbumPlayer</c>). Each song needs a
/// stream address from <see cref="JellyfinClient"/>, which works once and grants access, so never log it. Calls
/// wait for each other and for the engine, so stay off the UI thread.
/// </summary>
public sealed class MusicPlayer : IDisposable
{
    private readonly MusicHandle _handle;
    private readonly Lock _gate = new();

    private MusicPlayer(MusicHandle handle) => _handle = handle;

    /// <summary>Play an album from one of its songs.</summary>
    /// <param name="stream">The address of that song.</param>
    /// <param name="start">Its place in the album.</param>
    /// <param name="count">Songs in the album.</param>
    /// <param name="volume">Percent, up to 150.</param>
    /// <param name="silent">Decode without an audio device, for tests.</param>
    /// <exception cref="MusicException">Not a music stream, no such song, or the engine did not start.</exception>
    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public static unsafe MusicPlayer Open(string stream, int start, int count, double volume = 100, bool silent = false)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(start);
        ArgumentOutOfRangeException.ThrowIfNegative(count);
        if (!double.IsFinite(volume))
            throw new ArgumentOutOfRangeException(nameof(volume), volume, null);
        fixed (byte* text = Utf8Text.Encode(stream, nameof(stream)))
        {
            OkpCore.EnsureLiveMpv();
            var handle = LiveMpvMethods.okp_music_new(text, (nuint)start, (nuint)count, silent, volume);
            return handle.IsInvalid ? throw new MusicException() : new MusicPlayer(handle);
        }
    }

    /// <exception cref="MusicException">The engine did not answer.</exception>
    public MusicState State() => Request(new MusicStateRequest());

    /// <summary>Hand over the stream of the song after the current one. It is given back when the queue has
    /// changed since and expects another.</summary>
    /// <param name="index">The <see cref="MusicState.Next"/> it was made for.</param>
    /// <exception cref="MusicException">Not a music stream, or the engine refused it.</exception>
    public MusicState Append(int index, string stream)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        ArgumentNullException.ThrowIfNull(stream);
        return Request(new AppendMusic(index, stream), nameof(stream));
    }

    /// <summary>Move or remove a song other than the current one. Does nothing when <paramref name="current"/> no longer
    /// plays.</summary>
    /// <exception cref="MusicException">The engine failed.</exception>
    public MusicState Edit(int current, int target, MusicQueueEdit edit)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(current);
        ArgumentOutOfRangeException.ThrowIfNegative(target);
        return Request(new EditMusic(edit, current, target), nameof(edit));
    }

    /// <exception cref="MusicException">The engine failed.</exception>
    public MusicState SetPaused(bool paused) => Request(new PauseMusic(paused));

    /// <exception cref="MusicException">The engine failed.</exception>
    public MusicState TogglePause() => Request(new ToggleMusic());

    /// <exception cref="MusicException">Nothing to seek in yet, or the engine failed.</exception>
    public MusicState Seek(double seconds) => Request(new SeekMusic(Finite(seconds, nameof(seconds))));

    /// <param name="percent">Up to 150.</param>
    /// <exception cref="MusicException">The engine refused it.</exception>
    public MusicState SetVolume(double percent) => Request(new SetMusicVolume(Finite(percent, nameof(percent))));

    /// <summary>Stop, and give back the streams not played.</summary>
    public void Dispose()
    {
        lock (_gate)
            _handle.Dispose();
    }

    private unsafe MusicState Request(MusicRequest request, string parameter = "request")
    {
        fixed (byte* json = CoreJson.Encode(request, MusicJson.Default.MusicRequest, parameter))
        {
            string text;
            lock (_gate)
            {
                using var reply = LiveMpvMethods.okp_music_request(_handle, json);
                if (reply.IsInvalid)
                    throw new MusicException();
                text = reply.Read();
            }
            return CoreJson.Decode(text, MusicJson.Default.MusicState);
        }
    }

    private static double Finite(double value, string parameter) =>
        double.IsFinite(value) ? value : throw new ArgumentOutOfRangeException(parameter, value, null);
}

[JsonPolymorphic(TypeDiscriminatorPropertyName = "op")]
[JsonDerivedType(typeof(MusicStateRequest), "state")]
[JsonDerivedType(typeof(AppendMusic), "append")]
[JsonDerivedType(typeof(EditMusic), "edit")]
[JsonDerivedType(typeof(PauseMusic), "pause")]
[JsonDerivedType(typeof(ToggleMusic), "toggle")]
[JsonDerivedType(typeof(SeekMusic), "seek")]
[JsonDerivedType(typeof(SetMusicVolume), "volume")]
internal abstract record MusicRequest;

internal sealed record MusicStateRequest : MusicRequest;

internal sealed record AppendMusic(int Index, string Stream) : MusicRequest;

internal sealed record EditMusic(MusicQueueEdit Action, int Current, int Target) : MusicRequest;

internal sealed record PauseMusic(bool Paused) : MusicRequest;

internal sealed record ToggleMusic : MusicRequest;

internal sealed record SeekMusic(double Seconds) : MusicRequest;

internal sealed record SetMusicVolume(double Volume) : MusicRequest;

internal sealed class MusicEditConverter()
    : JsonStringEnumConverter<MusicQueueEdit>(JsonNamingPolicy.CamelCase, allowIntegerValues: false);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter), typeof(MusicEditConverter)])]
[JsonSerializable(typeof(MusicRequest))]
[JsonSerializable(typeof(MusicState))]
internal sealed partial class MusicJson : JsonSerializerContext;
