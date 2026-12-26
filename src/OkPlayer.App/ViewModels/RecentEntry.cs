using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;

namespace OkPlayer.App.ViewModels;

/// <summary>A continue-watching poster card on the welcome screen, projected from a history record.</summary>
public sealed partial class RecentEntry : ObservableObject
{
    public string Path { get; set; } = string.Empty;
    public string Title { get; set; } = string.Empty;
    public string Meta { get; set; } = string.Empty;      // "2016 · 2h 16m" style
    public string TimeLeft { get; set; } = string.Empty;  // "16m left" badge; empty when the length is not known
    public Visibility BadgeVisibility => TimeLeft.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public double Progress { get; set; }                   // 0..1, drives the progress bar
    public double ProgressFillWidth => Progress * 194;     // px fill against the 194px shelf-card width
    public string CardName => TimeLeft.Length > 0 ? $"{Title}, {TimeLeft}" : Title; // for screen readers
    public Brush? PlaceholderGradient { get; set; }        // shown until/without a poster
    [ObservableProperty] private ImageSource? _poster;     // cached poster frame (fills in async)
}

/// <summary>A saved bookmark shown in the Chapters panel's BOOKMARKS section.</summary>
public sealed class BookmarkEntry
{
    public double Time { get; set; }
    public string TimeText { get; set; } = string.Empty;
}
