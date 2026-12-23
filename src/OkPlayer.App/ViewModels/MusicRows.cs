using System.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.App.ViewModels;

/// <summary>An album, artist or folder in the list of the music library.</summary>
public sealed class MusicGroupRow(MusicGroup group, string glyph) : INotifyPropertyChanged
{
    private ImageSource? _cover;

    public MusicGroup Group { get; } = group;
    public string Glyph { get; } = glyph;
    public string Title => Group.Title;
    public string Detail => Group.Detail.Length > 0 ? Group.Detail : Group.Summary;

    /// <summary>The picture beside the songs, once it was looked for and found.</summary>
    public ImageSource? Cover
    {
        get => _cover;
        set
        {
            _cover = value;
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(Cover)));
        }
    }

    internal bool CoverAsked { get; set; }

    public event PropertyChangedEventHandler? PropertyChanged;

    public override string ToString() => $"{Title}, {Detail}"; // what a screen reader says
}

/// <summary>A song in the music library.</summary>
/// <param name="song">The song.</param>
/// <param name="inAlbum">It is listed with its album, so its number says more than its album.</param>
public sealed class MusicSongRow(MusicSong song, bool inAlbum)
{
    public MusicSong Song { get; } = song;
    public string Number => inAlbum && Song.Number is { } number ? number.ToString() : "";
    public string Title => Song.Title;
    public string Detail { get; } = inAlbum ? song.Artist ?? "" : string.Join(" \u00B7 ", song.Artist ?? MusicLibrary.UnknownArtist, song.Album);
    public Visibility DetailVisibility => Detail.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public string Length => Song.Duration is { } seconds ? TimeCode.Format(seconds) : "";
    public string PlayName => $"Play {Title}";

    public override string ToString() => string.Join(", ", Title, Detail);
}
