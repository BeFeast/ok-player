using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml.Media;

namespace OkPlayer.App.ViewModels;

/// <summary>A continue-watching poster card on the welcome screen, projected from a history record.</summary>
public sealed partial class RecentEntry : ObservableObject
{
    public string Path { get; set; } = string.Empty;
    public string Title { get; set; } = string.Empty;
    public string Meta { get; set; } = string.Empty;      // "2016 · 2h 16m" style
    public string TimeLeft { get; set; } = string.Empty;  // "16m left" badge
    public double Progress { get; set; }                   // 0..1, drives the progress bar
    public string AccessibleName => string.IsNullOrEmpty(TimeLeft) ? Title : $"{Title}, {TimeLeft}";
    [ObservableProperty] private double _frameWidth;
    [ObservableProperty] private double _frameHeight;
    [ObservableProperty] private double _titleSize = 14;
    [ObservableProperty] private int _titleLines = 1;
    [ObservableProperty] private Microsoft.UI.Xaml.Thickness _inset;
    public Brush? PlaceholderGradient { get; set; }        // shown until/without a poster
    [ObservableProperty] private ImageSource? _poster;     // cached poster frame (fills in async)
}

/// <summary>A saved bookmark shown in the Chapters panel's BOOKMARKS section.</summary>
public sealed class BookmarkEntry
{
    public double Time { get; set; }
    public string TimeText { get; set; } = string.Empty;
}

/// <summary>One file in the Up-Next panel's "from this folder" list (projected from the folder playlist).</summary>
public sealed class PlaylistRow
{
    public int Index { get; set; }
    public string Path { get; set; } = string.Empty;
    public string Title { get; set; } = string.Empty;
    public bool IsCurrent { get; set; }   // the now-playing file (highlighted)
    public bool IsNext { get; set; }      // the very next file (gets the NEXT badge)
    public bool IsWatched { get; set; }   // seen before (per-file memory) — dimmed + check glyph

    public Microsoft.UI.Xaml.Visibility CurrentVisibility => Vis(IsCurrent);
    public Microsoft.UI.Xaml.Visibility NextVisibility => Vis(IsNext && !IsCurrent);
    // Leading marker, mutually exclusive: the now-playing row gets the accent "playing" glyph; a previously
    // seen row gets a check; everything else gets the hollow circle.
    public Microsoft.UI.Xaml.Visibility PlayingVisibility => Vis(IsCurrent);
    public Microsoft.UI.Xaml.Visibility CheckVisibility => Vis(IsWatched && !IsCurrent);
    public Microsoft.UI.Xaml.Visibility CircleVisibility => Vis(!IsWatched && !IsCurrent);
    public double RowOpacity => IsWatched && !IsCurrent ? 0.55 : 1.0;
    public bool CanMoveUp => Index > 0;
    public bool CanMoveDown { get; set; }
    public bool CanPlayNext { get; set; }
    public bool CanRemove { get; set; }

    private static Microsoft.UI.Xaml.Visibility Vis(bool v) =>
        v ? Microsoft.UI.Xaml.Visibility.Visible : Microsoft.UI.Xaml.Visibility.Collapsed;
}
