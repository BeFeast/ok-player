using System.Collections.Generic;
using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OkPlayer.App.Services;

namespace OkPlayer.App.ViewModels;

/// <summary>One row in the History list, projected from a <see cref="FileRecord"/> via
/// <see cref="HistoryFormat"/>. Carries everything the row template binds: the title/folder/when text,
/// the resume-state (a finished chip, a "time left" countdown, or a "barely started" hint), the
/// thumbnail and the two layouts of the same accessible button.</summary>
public sealed partial class HistoryRow : ObservableObject
{
    public string Path { get; init; } = string.Empty;
    public string Title { get; init; } = string.Empty;
    public string Folder { get; init; } = string.Empty;
    public string When { get; init; } = string.Empty;
    public HistoryStateKind StateKind { get; init; }
    public string StateLabel { get; init; } = string.Empty;
    public double Percent { get; init; } // 0..1 watched fraction, drives the thumbnail fill

    public Brush? PlaceholderGradient { get; init; } // shown until/without a poster
    [ObservableProperty] private ImageSource? _poster;

    public bool IsFinished => StateKind == HistoryStateKind.Finished;
    public string Status => $"{(IsFinished ? "Finished" : StateLabel)} · {When}";
    public string AccessibleName => $"{Title}, {Status}, {Folder}";
    public Visibility FillVisibility => Vis(!IsFinished);
    public double ThumbOpacity => IsFinished ? 0.65 : 1.0;
    public double Progress => System.Math.Clamp(Percent, 0, 1);
    [ObservableProperty] private double _itemWidth;
    [ObservableProperty] private bool _isGrid;
    public double FrameWidth => IsGrid ? ItemWidth : 108;
    public double FrameHeight => IsGrid ? System.Math.Round(ItemWidth * 9 / 16) : 72;
    public int CaptionColumn => IsGrid ? 0 : 1;
    public int CaptionRow => IsGrid ? 1 : 0;
    public Visibility FolderVisibility => Vis(!IsGrid);

    partial void OnIsGridChanged(bool value)
    {
        OnPropertyChanged(nameof(CaptionColumn));
        OnPropertyChanged(nameof(CaptionRow));
        OnPropertyChanged(nameof(FolderVisibility));
        OnItemWidthChanged(ItemWidth);
    }

    partial void OnItemWidthChanged(double value)
    {
        OnPropertyChanged(nameof(FrameWidth));
        OnPropertyChanged(nameof(FrameHeight));
    }

    private static Visibility Vis(bool b) => b ? Visibility.Visible : Visibility.Collapsed;
}

/// <summary>A day-bucket group in the History list (e.g. "TODAY") and its rows. Search mode collapses
/// every match into one header-less group.</summary>
public sealed class HistoryGroup
{
    public string Header { get; init; } = string.Empty;
    public bool ShowHeader { get; init; }
    public Visibility HeaderVisibility => ShowHeader ? Visibility.Visible : Visibility.Collapsed;
    public IReadOnlyList<HistoryRow> Rows { get; init; } = System.Array.Empty<HistoryRow>();
}
