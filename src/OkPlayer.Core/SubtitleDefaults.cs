using System;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>The subtitle settings that have to be written to the engine.</summary>
[Flags]
public enum SubtitleChanges { None = 0, Size = 1, Style = 2, Position = 4, All = Size | Style | Position }

/// <summary>Remembers the subtitle settings the player has seen. Saving any other setting must not write them
/// again: the size may have been changed for the playing film alone.</summary>
public sealed class SubtitleDefaults(AppSettings initial)
{
    private (double Size, string Style, int Position) _seen = Read(initial);

    /// <summary>What differs from the last call. The settings object is edited in place, so its values are
    /// compared, not the object.</summary>
    public SubtitleChanges Update(AppSettings settings)
    {
        var (before, now) = (_seen, Read(settings));
        _seen = now;
        return (before.Size != now.Size ? SubtitleChanges.Size : 0)
            | (before.Style != now.Style ? SubtitleChanges.Style : 0)
            | (before.Position != now.Position ? SubtitleChanges.Position : 0);
    }

    private static (double Size, string Style, int Position) Read(AppSettings settings)
        => (settings.SubtitleScale, settings.SubtitleStyle, settings.SubtitlePosition);
}
