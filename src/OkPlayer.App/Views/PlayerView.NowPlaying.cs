using System;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Music;

namespace OkPlayer.App.Views;

/// <summary>What is said about the playing song and its queue: the artist and album on Now Playing, the way to its
/// album in the library, and the line over Up Next.</summary>
public sealed partial class PlayerView
{
    private readonly NowPlayingCaption _caption = new();

    /// <summary>A song is on the canvas. The lines of the previous one go at once; its own come when they are
    /// read.</summary>
    private void ShowNowPlayingTags()
    {
        if (!_caption.Show(_opens.Current))
            return;
        RenderCaption();
        ReadCaption();
        if (_currentPath is { } path)
            _ = Music().ScanFor(path); // tells when it is done
        ShowAlbumCommand();
    }

    /// <summary>Tags came late, or a stream went on to its next song.</summary>
    private void OnNowPlayingTagsChanged()
    {
        if (Vm.HasMedia && _caption.IsFor(_opens.Current)) // else they are read when the song is shown
            ReadCaption();
    }

    private async void ReadCaption()
    {
        int asked = _caption.Ask();
        try
        {
            TrackMetadata tags = await Vm.ReadMetadataAsync();
            if (!_viewUnloaded && _caption.Answer(asked, _opens.Current, tags.Artist, tags.Album))
                RenderCaption();
        }
        catch (Exception ex)
        {
            Log.Exception("now playing: reading the tags", ex);
        }
    }

    private void RenderCaption()
    {
        Line(AudioArtist, "Artist", _caption.Artist);
        Line(AudioAlbum, "Album", _caption.Album);

        static void Line(TextBlock line, string what, string? text)
        {
            line.Text = text ?? string.Empty;
            line.Visibility = VisIf(text is not null);
            AutomationProperties.SetName(line, text is null ? string.Empty : $"{what}: {text}");
            ToolTipService.SetToolTip(line, text); // it may be cut
        }
    }

    /// <summary>"Show album" is there while the library has the playing song. A scan may find it, or lose it.</summary>
    private void ShowAlbumCommand()
    {
        if (_viewUnloaded)
            return;
        MusicGroup? album = _currentPath is { } path && _caption.IsFor(_opens.Current) ? _music?.Library.AlbumOf(path) : null;
        bool hadFocus = ShowAlbumButton.FocusState != FocusState.Unfocused;
        ShowAlbumButton.Visibility = VisIf(album is not null);
        AutomationProperties.SetName(ShowAlbumButton, album is null ? "Show album" : $"Show album: {album.Title}");
        ToolTipService.SetToolTip(ShowAlbumButton, album?.Title);
        if (hadFocus && album is null)
            Focus(FocusState.Programmatic); // or the keyboard would be left on a button that is gone
    }

    private void OnShowAlbumClick(object sender, RoutedEventArgs e)
    {
        if (_currentPath is not { } path)
            return;
        OpenMusicLibrary();
        _musicWindow?.ShowAlbum(path);
    }

    private void ShowUpNextHeader(QueueHeader? header)
    {
        UpNextHeader.Visibility = VisIf(header is not null);
        UpNextHeaderTitle.Text = header?.Title ?? string.Empty;
        UpNextHeaderCount.Text = header?.Count ?? string.Empty;
        AutomationProperties.SetName(UpNextHeaderTitle, header?.Text ?? string.Empty);
        ToolTipService.SetToolTip(UpNextHeader, header?.Text);
    }
}
