namespace OkPlayer.Core.Jellyfin;

/// <summary>The Windows shell's presentation state. The native core owns intro intervals and seek targets.</summary>
public sealed class SkipIntroOffer(Func<string, double, double, bool, double?> ask)
{
    private string? _offeredFor;

    public bool Poll(string? location, double position, double duration)
    {
        _offeredFor = location is not null && ask(location, position, duration, false).HasValue
            ? location : null;
        return _offeredFor is not null;
    }

    public double? Press(string location, double position, double duration)
    {
        if (_offeredFor != location)
            return null;

        _offeredFor = null;
        return ask(location, position, duration, true);
    }

    public static bool AcceptsReturn(
        string? key, ShortcutModifiers modifiers, ShortcutAction? binding, bool playbackHasFocus)
        => key == "Return" && modifiers == default && binding is null && playbackHasFocus;
}
