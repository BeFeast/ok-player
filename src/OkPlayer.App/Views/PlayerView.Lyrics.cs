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

/// <summary>The lyrics panel of a song, and Stage over it. What it shows and when LRCLIB may be asked is decided by
/// <see cref="LyricsSession"/>; opening the panel never goes online.</summary>
public sealed partial class PlayerView
{
    private readonly LyricsSession _lyrics = LyricsService.CreateSession();
    private readonly ObservableCollection<LyricRow> _lyricRows = new();
    private LrcDocument _lyricSheet = LrcDocument.Empty; // the one the rows are made of
    private int _lyricsActiveIndex = -1;                 // the highlighted row, or -1
    private readonly LyricsPanel _lyricsPanel = new();   // what the viewer has open; it follows from song to song
    private bool _songOnCanvas;                          // not behind Home, not between two songs, not a video
    private LyricsStage? _stage;                         // what Stage shows
    private readonly Windows.UI.ViewManagement.UISettings _motion = new(); // "Animation effects" of Windows
    private int _lyricsRead;                             // only the last reading of the tags counts

    private bool LyricsShown => _lyricsPanel.IsOpen && _songOnCanvas;

    private void WireLyrics()
    {
        LyricsList.ItemsSource = _lyricRows;
        _lyrics.Changed += RenderLyrics;
        Vm.LoadFailed += CloseLyrics;
        RenderLyrics();
    }

    private void OnLyricsToggle(object sender, RoutedEventArgs e)
    {
        if (_lyricsPanel.IsOpen)
        {
            CloseLyrics();
            return;
        }
        _lyricsPanel.Open();
        LyricsAppeared();
    }

    private void OnLyricsClose(object sender, RoutedEventArgs e) => CloseLyrics();

    private void CloseLyrics()
    {
        _lyricsPanel.Close();
        PlaceLyrics();
    }

    /// <summary>Esc. False when there was nothing to leave.</summary>
    private bool StepOutOfLyrics()
    {
        if (!LyricsShown)
            return false;
        _lyricsPanel.StepBack(_lyrics.View);
        PlaceLyrics();
        FollowLyrics(force: true); // the panel has not followed the song while Stage covered it
        Focus(FocusState.Programmatic); // the button that had it may be gone
        return true;
    }

    /// <summary>A song is on the canvas: show what the viewer has open.</summary>
    private void ShowLyrics()
    {
        if (_songOnCanvas)
            return;
        _songOnCanvas = true;
        if (_lyricsPanel.IsOpen)
            LyricsAppeared();
    }

    private void LyricsAppeared()
    {
        PlaceLyrics();
        ObserveLyrics();
        FollowLyrics(force: true);
    }

    /// <summary>The song has left the canvas. Between two songs, and behind Home, the panel stays wanted; a video
    /// ends that.</summary>
    private void HideLyrics(bool hasPicture)
    {
        _songOnCanvas = false;
        if (hasPicture)
            _lyricsPanel.Close();
        PlaceLyrics();
    }

    private void PlaceLyrics()
    {
        bool stage = LyricsShown && _lyricsPanel.ShowsStage(_lyrics.View);
        LyricsOverlay.Visibility = VisIf(LyricsShown && !stage);
        LyricsStageSurface.Visibility = VisIf(stage);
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
        LyricsStageButton.Visibility = VisIf(LyricsPanel.CanStage(view));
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

        PlaceLyrics();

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
        bool moved = index != _lyricsActiveIndex;
        _lyricsActiveIndex = index;
        if (index >= 0)
            _lyricRows[index].IsActive = true;
        if (_lyricsPanel.ShowsStage(_lyrics.View))
            RenderStage(moved);
        else if (index >= 0)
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

    private void OnLyricsStageClick(object sender, RoutedEventArgs e)
    {
        _lyricsPanel.OpenStage();
        PlaceLyrics();
        FollowLyrics(force: true);
        Focus(FocusState.Programmatic);
    }

    private void OnLyricsStageBackClick(object sender, RoutedEventArgs e) => StepOutOfLyrics();

    private void OnLyricsStageSizeChanged(object sender, SizeChangedEventArgs e) => FitStage();

    private void OnStageCurrentClick(object sender, RoutedEventArgs e) => SeekToStageLine(_stage?.Current);

    private void OnStageNextClick(object sender, RoutedEventArgs e) => SeekToStageLine(_stage?.Next);

    private void SeekToStageLine(StageLine? line)
    {
        if (line?.Seconds is { } seconds)
            SeekToLyric(seconds);
    }

    private void RenderStage(bool moved)
    {
        _stage = LyricsStage.At(_lyricSheet, _lyricsActiveIndex);
        StageCurrentText.Text = _stage.Current.Text;
        StageCurrentButton.IsHitTestVisible = StageCurrentButton.IsTabStop = _stage.Current.Seconds is not null;
        StageNextText.Text = _stage.Next?.Text ?? string.Empty;
        StageNextButton.IsHitTestVisible = StageNextButton.IsTabStop = _stage.Next?.Seconds is not null;
        StageNextButton.Visibility = VisIf(_stage.Next is not null);
        FitStage();
        if (moved && _motion.AnimationsEnabled)
            StageLineSb.Begin();
        else
            StageLineSb.Stop();
    }

    // The margins of the two lines in the XAML: of their grid, and of the text inside its button.
    private const double StageSideMargin = 36 + 12;
    private const double StageEndMargin = 92;

    /// <summary>Text as large as this player allows, smaller only for a line that would not fit its place.</summary>
    private void FitStage()
    {
        double width = Math.Max(1, ActualWidth - 2 * StageSideMargin);
        double height = Math.Max(0, ActualHeight - 2 * StageEndMargin);
        double size = LyricsStage.TextSize(ActualWidth, ActualHeight);
        Fit(StageCurrentText, size, height / 2 - 16);
        Fit(StageNextText, size * 0.6, height / 4 - 12);

        void Fit(TextBlock line, double wanted, double room)
        {
            line.MaxHeight = double.PositiveInfinity; // or it would be measured with the limit of the previous line
            line.FontSize = LyricsStage.Fit(wanted, room, fontSize =>
            {
                line.FontSize = fontSize;
                line.Measure(new Windows.Foundation.Size(width, double.PositiveInfinity));
                return line.DesiredSize.Height;
            });
            line.MaxHeight = Math.Max(line.FontSize * 1.5, room); // too long even so: end it with an ellipsis
        }
    }
}
