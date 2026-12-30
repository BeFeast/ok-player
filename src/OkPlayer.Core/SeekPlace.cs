namespace OkPlayer.Core;

/// <summary>The clock shows an absolute seek immediately. Like okp-mpv's SeekUnderWay, allow
/// three seconds for a server to answer when leaving. Periodic saves always use playback.</summary>
public sealed class SeekPlace(TimeProvider? clock = null)
{
    private readonly TimeProvider _clock = clock ?? TimeProvider.System;
    private long? _asked;
    public double Played { get; private set; }

    public void Asked() => _asked = _clock.GetTimestamp();

    public void Reached(double seconds)
    {
        Played = seconds;
        _asked = null;
    }

    public double Leaving(double shown) =>
        _asked is { } start && _clock.GetElapsedTime(start) < TimeSpan.FromSeconds(3) ? shown : Played;
}
