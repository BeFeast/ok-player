using System;
using System.Collections.ObjectModel;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Lyrics;

namespace OkPlayer.App.Views;

/// <summary>The lyrics panel of a song. What it shows and when LRCLIB may be asked is decided by
/// <see cref="LyricsSession"/>; opening the panel never goes online.</summary>
public sealed partial class PlayerView
{
    private readonly LyricsSession _lyrics = LyricsService.CreateSession();
    private readonly ObservableCollection<LyricRow> _lyricRows = new();
    private LrcDocument _lyricSheet = LrcDocument.Empty; // the one the rows are made of
    private int _lyricsActiveIndex = -1;                 // the highlighted row, or -1
    private bool _lyricsOpen;                            // the viewer wants the panel; it follows from song to song
    private int _lyricsRead;                             // only the last reading of the tags counts

    private bool LyricsShown => LyricsOverlay.Visibility == Visibility.Visible;

    private void WireLyrics()
    {
        LyricsList.ItemsSource = _lyricRows;
        _lyrics.Changed += RenderLyrics;
        Vm.LoadFailed += CloseLyrics;
        RenderLyrics();
    }

    private void OnLyricsToggle(object sender, RoutedEventArgs e)
    {
        if (LyricsShown)
        {
            CloseLyrics();
            return;
        }
        _lyricsOpen = true;
        ShowLyrics();
    }

    private void OnLyricsClose(object sender, RoutedEventArgs e) => CloseLyrics();

    private void CloseLyrics()
    {
        _lyricsOpen = false;
        LyricsOverlay.Visibility = Visibility.Collapsed;
    }

    /// <summary>Esc. False when there was nothing to leave.</summary>
    private bool StepOutOfLyrics()
    {
        if (!LyricsShown)
            return false;
        CloseLyrics();
        return true;
    }

    /// <summary>A song is on the canvas: show the panel if the viewer has it open.</summary>
    private void ShowLyrics()
    {
        if (!_lyricsOpen || LyricsShown)
            return;
        LyricsOverlay.Visibility = Visibility.Visible;
        ObserveLyrics();
        FollowLyrics(force: true);
    }

    /// <summary>The song has left the canvas. Between two songs, and behind Home, the panel stays wanted; a video
    /// ends that.</summary>
    private void HideLyrics(bool hasPicture)
    {
        if (hasPicture)
            CloseLyrics();
        else
            LyricsOverlay.Visibility = Visibility.Collapsed;
    }

    /// <summary>Another file is being opened, or none.</summary>
    private void ForgetLyrics()
    {
        _lyricsRead++;
        _lyrics.Reset();
    }

    /// <summary>Tell the session which song plays and what its tags say, while the panel is open.</summary>
    private async void ObserveLyrics()
    {
        if (!LyricsShown || !Vm.HasMedia || _currentPath is not { } path)
            return; // until the media is ready the engine still answers with the tags of the previous song
        int read = ++_lyricsRead;
        try
        {
            TrackMetadata tags = await Vm.ReadMetadataAsync();
            if (read != _lyricsRead || _viewUnloaded)
                return;
            await _lyrics.ObserveAsync(
                new LyricsTrack(path, tags.Title, tags.Artist, tags.Album, tags.DurationSeconds), _history.Private);
        }
        catch (Exception ex)
        {
            Log.Exception("lyrics: reading the song", ex);
        }
    }

    private async void OnLyricsActionClick(object sender, RoutedEventArgs e)
    {
        if (_lyrics.View.Action == LyricsAction.Cancel)
        {
            _lyrics.CancelLookUp();
            return;
        }
        try { await _lyrics.LookUpAsync(); }
        catch (Exception ex) { Log.Exception("lyrics: looking up online", ex); }
    }

    private void RenderLyrics()
    {
        if (_viewUnloaded)
            return;
        LyricsView view = _lyrics.View;
        LyricsHeader.Text = view.Header;
        LyricsBadge.Text = view.Badge ?? string.Empty;
        LyricsBadge.Visibility = VisIf(view.Badge is not null);
        LyricsList.Visibility = VisIf(view.HasSheet);
        LyricsList.IsItemClickEnabled = view.State == LyricsState.Synced; // plain lines have no place in the song

        LyricsBusy.IsActive = view.IsBusy;
        LyricsBusy.Visibility = VisIf(view.IsBusy);
        LyricsIcon.Visibility = VisIf(!view.IsBusy);
        LyricsIcon.Glyph = view.State switch
        {
            LyricsState.Invalid or LyricsState.Failed => "\uE7BA", // warning
            LyricsState.NotFound => "\uE721",                      // search
            _ => "\uE8D6",                                         // note
        };
        LyricsMessage.Text = view.Message ?? string.Empty;
        LyricsDetail.Text = view.Detail ?? string.Empty;
        LyricsDetail.Visibility = VisIf(!string.IsNullOrEmpty(view.Detail));
        bool hadFocus = LyricsActionButton.FocusState != FocusState.Unfocused;
        LyricsActionButton.Content = view.ActionText;
        LyricsActionButton.Visibility = VisIf(view.ActionText is not null);
        LyricsStatus.Visibility = VisIf(!view.HasSheet);
        if (hadFocus && view.ActionText is null)
            Focus(FocusState.Programmatic); // or the keyboard would be left on a button that is gone

        if (ReferenceEquals(view.Sheet, _lyricSheet))
            return;
        _lyricSheet = view.Sheet;
        _lyricsActiveIndex = -1;
        _lyricRows.Clear();
        foreach (LrcLine line in view.Sheet.Lines)
            _lyricRows.Add(new LyricRow(LyricsText.Of(line), line.Time.TotalSeconds));
        FollowLyrics(force: true);
    }

    /// <summary>Highlight the line at the playhead and bring it into view. Runs on every tick, so it touches the list
    /// only when the line changes.</summary>
    private void FollowLyrics(bool force = false)
    {
        if (!LyricsShown || !_lyricSheet.HasTimings)
            return;
        int index = LyricSync.ActiveIndex(_lyricSheet.Lines, Vm.Position);
        if (index == _lyricsActiveIndex && !force)
            return;
        if (_lyricsActiveIndex >= 0)
            _lyricRows[_lyricsActiveIndex].IsActive = false;
        _lyricsActiveIndex = index;
        if (index < 0)
            return;
        _lyricRows[index].IsActive = true;
        LyricsList.ScrollIntoView(_lyricRows[index]);
    }

    private void OnLyricLineClick(object sender, ItemClickEventArgs e)
    {
        if (_lyricSheet.HasTimings && e.ClickedItem is LyricRow row)
            SeekToLyric(row.Time);
    }

    private void SeekToLyric(double seconds)
    {
        Vm.SeekToSeconds(seconds);
        RevealChrome();
    }
}
