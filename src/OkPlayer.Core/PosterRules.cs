namespace OkPlayer.Core;

/// <summary>What the brightness of a frame makes of it as a poster. The numbers are those of the C ABI.</summary>
public enum PosterLight
{
    /// <summary>It would read as a black block.</summary>
    Black = 0,
    /// <summary>It will do when no brighter one is found.</summary>
    Usable = 1,
    /// <summary>Clearly lit: there is no need to look further.</summary>
    Lit = 2,
}

/// <summary>Where to look for a poster and what is too dark for one. The shared core decides
/// (<see cref="Ffi.PosterRules"/>).</summary>
public interface IPosterRules
{
    /// <summary>The seconds of a film to look at, in order.</summary>
    /// <param name="duration">Seconds, or null when unknown.</param>
    IReadOnlyList<double> Offsets(double? duration);

    /// <param name="luma">Mean brightness, 0 to 255.</param>
    PosterLight Judge(double luma);

    /// <summary>For one playback of an online video.</summary>
    IPlaybackPosterSampler Sampler();
}

/// <summary>Which frames of one playback of an online video to take for its poster. Calls must not overlap.</summary>
public interface IPlaybackPosterSampler : IDisposable
{
    /// <summary>Whether to take the frame at this place now; true counts as an attempt.</summary>
    bool Begin(double position, double duration);

    /// <summary>Whether a frame is usable and brighter than the one kept so far.</summary>
    bool IsBetter(double luma);

    /// <summary>The frame is stored.</summary>
    void Keep(double luma);
}

/// <summary>A frame that was written to a file.</summary>
/// <param name="Luma">Its mean brightness, 0 to 255.</param>
/// <param name="Duration">The length of the film as the decoder found it, or 0.</param>
public readonly record struct PosterShot(double Luma, double Duration);

public enum PosterCover
{
    /// <summary>The cover is in the file asked for.</summary>
    Found,
    /// <summary>There is none where it was looked for.</summary>
    None,
    /// <summary>It could not be told now.</summary>
    Unknown,
}

/// <summary>Decodes and measures pictures for <see cref="PosterQueue"/>. Every call comes from a background thread and
/// may be abandoned while it waits for a disk.</summary>
public interface IPosterMaker
{
    /// <summary>Write one frame of a film to <paramref name="file"/>. The film is open for this one frame only, so that
    /// it can be moved or deleted soon after. Null when nothing was decoded.</summary>
    /// <param name="seconds">Where, or null for the first frame.</param>
    /// <param name="loaded">The film is the one in the player: take the frame from the engine that has it open.</param>
    Task<PosterShot?> FrameAsync(string film, double? seconds, string file, bool loaded, CancellationToken cancel);

    /// <summary>Write the cover of a song to <paramref name="file"/>: an image beside it, or the one inside it.</summary>
    /// <param name="lookInside">Whether the song itself may be read.</param>
    Task<PosterCover> CoverAsync(string song, string file, bool lookInside, CancellationToken cancel);

    /// <summary>Write the frame that the player shows now, without subtitles, to <paramref name="file"/>. False when
    /// there is none.</summary>
    Task<bool> CaptureAsync(string file, CancellationToken cancel);

    /// <summary>The mean brightness of a picture, or null when it cannot be read.</summary>
    Task<double?> LumaAsync(string picture);
}
