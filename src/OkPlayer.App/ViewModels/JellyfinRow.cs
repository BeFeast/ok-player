using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.ViewModels;

/// <summary>A heading, or a folder or title, in the Jellyfin window.</summary>
public sealed partial class JellyfinRow : ObservableObject
{
    public string Title { get; init; } = string.Empty;
    public string Detail { get; init; } = string.Empty;
    public string Glyph { get; init; } = string.Empty;
    public double Progress { get; init; }

    /// <summary>Null for a heading.</summary>
    public JellyfinEntry? Entry { get; init; }

    [ObservableProperty] private ImageSource? _poster;

    public Visibility HeadingVisibility => Entry is null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility EntryVisibility => Entry is null ? Visibility.Collapsed : Visibility.Visible;
    public Visibility DetailVisibility => Detail.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public Visibility ProgressVisibility => Progress > 0 ? Visibility.Visible : Visibility.Collapsed;
    public Visibility FolderVisibility => Entry is { Folder: true } ? Visibility.Visible : Visibility.Collapsed;

    public static JellyfinRow Heading(string title) => new() { Title = title };

    public static JellyfinRow Of(JellyfinEntry entry) => new()
    {
        Entry = entry,
        Title = entry.Title,
        Detail = JellyfinText.Detail(entry),
        Progress = entry.Video?.Progress ?? 0,
        Glyph = entry switch
        {
            { Kind: "MusicAlbum" } => "\uE93C",
            { Folder: true } => "\uE8B7",
            { Video: not null } => "\uE714",
            { Kind: "Photo" } => "\uE91B",
            _ => "\uE8D6",
        },
    };

    /// <summary>What a screen reader says.</summary>
    public override string ToString() => Detail.Length > 0 ? $"{Title}, {Detail}" : Title;
}
