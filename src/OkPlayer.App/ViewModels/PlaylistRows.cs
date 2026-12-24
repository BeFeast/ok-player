using System;
using System.ComponentModel;
using System.Linq;
using Microsoft.UI.Xaml;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Playlists;

namespace OkPlayer.App.ViewModels;

/// <summary>A saved playlist in the list of the Playlists window.</summary>
public sealed class PlaylistRow(SavedPlaylist playlist)
{
    public SavedPlaylist Playlist { get; } = playlist;
    public string Title => Playlist.Label;
    public string Detail { get; } = PlaylistText.Caption(playlist);
    public string Glyph => Playlist.Content is PlaylistContent.Original ? "\uE71B" : "\uE90B";
    public string PlayName => $"Play {Title}";

    public override string ToString() => $"{Title}, {Detail}"; // what a screen reader says
}

/// <summary>An entry of the chosen playlist.</summary>
/// <param name="canStart">Play can begin here. The page of a YouTube playlist may have another order by then.</param>
public sealed class PlaylistEntryRow(PlaylistEntry entry, int index, bool canStart) : INotifyPropertyChanged
{
    private EntryState _state;

    public int Index { get; } = index;
    public string Number => (Index + 1).ToString();
    public string Title => entry.Label;
    public string Source { get; } = PlaylistText.SourceName(entry.Source);
    public string Hint { get; } = entry.Source is PlaylistSource.Local file ? file.Path : entry.Label;
    public string PlayName => $"Play from {Title}";
    public bool CanStart { get; } = canStart;
    public Visibility StartVisibility => CanStart ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>What the disk said about the file.</summary>
    public EntryState State
    {
        get => _state;
        set
        {
            if (_state == value)
                return;
            _state = value;
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(null));
        }
    }

    public string Problem => PlaylistText.StateName(_state);
    public Visibility ProblemVisibility => Problem.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public double TitleOpacity => Problem.Length > 0 ? 0.55 : 1.0;

    public event PropertyChangedEventHandler? PropertyChanged;

    public override string ToString() => string.Join(", ", new[] { Title, Source, Problem }.Where(text => text.Length > 0));
}
