namespace OkPlayer.Core;

/// <summary>The A–B loop as libmpv reports it, and what the viewer is told of it: only what they have changed themselves.</summary>
public sealed class AbLoop
{
    private bool _wasSet;  // "cleared" is news only then
    private bool _returns; // the loop is one the film had before

    /// <summary>In seconds, or null.</summary>
    public double? From { get; set; }

    /// <summary>In seconds, or null.</summary>
    public double? To { get; set; }

    /// <summary>The file is closed or replaced, and the loop goes with it.</summary>
    public void Ends() => (From, To, _wasSet, _returns) = (null, null, false, false);

    /// <summary>The film is loaded once more, with the loop it had.</summary>
    public void Returns(FilmLook look) => _returns = look.LoopFrom is not null || look.LoopTo is not null;

    /// <summary>The viewer changes it.</summary>
    public void Toggled() => _returns = false;

    /// <summary>libmpv has reported a change.</summary>
    /// <param name="loaded">A file is. Without one the loop has gone with it, and there may be something else to say.</param>
    /// <returns>For the viewer, or null.</returns>
    public string? News(bool loaded)
    {
        if (!loaded)
        {
            _wasSet = false;
            return null;
        }
        string? news = (From, To) switch
        {
            ({ } from, { } to) => $"A–B loop: {Clock(from)} – {Clock(to)}",
            ({ } from, null) => $"A–B loop: start at {Clock(from)}",
            (null, { } to) => $"A–B loop: end at {Clock(to)}",
            _ => _wasSet ? "A–B loop cleared" : null,
        };
        _wasSet = From is not null || To is not null;
        return _returns ? null : news;
    }

    private static string Clock(double seconds)
    {
        var time = TimeSpan.FromSeconds(Math.Max(0, seconds));
        return time.TotalHours >= 1 ? $"{(int)time.TotalHours}:{time.Minutes:00}:{time.Seconds:00}" : $"{time.Minutes}:{time.Seconds:00}";
    }
}
