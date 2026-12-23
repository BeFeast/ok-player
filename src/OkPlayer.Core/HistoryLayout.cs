using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>How History shows its items: compact rows or poster cards.</summary>
public enum HistoryLayout { List, Grid }

/// <summary>The remembered <see cref="HistoryLayout"/>, <c>appearance.history_layout</c> in settings.json.</summary>
public static class HistoryLayouts
{
    /// <summary>The stored choice. Rows when none was made, or for a value of a newer version.</summary>
    public static HistoryLayout Of(AppSettings settings)
        => settings.HistoryLayout == "Grid" ? HistoryLayout.Grid : HistoryLayout.List;

    /// <summary>Remember a choice. False when it is what History shows already, and nothing is written.</summary>
    public static bool Choose(SettingsService settings, HistoryLayout layout)
    {
        if (Of(settings.Current) == layout)
            return false;
        settings.Current.HistoryLayout = layout == HistoryLayout.Grid ? "Grid" : "List";
        settings.Save();
        return true;
    }
}
