using System;
using System.ComponentModel;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Mpv;

namespace OkPlayer.App.Views;

/// <summary>Karaoke in the lyrics panel. What is possible, and when, is decided by the core behind
/// <see cref="KaraokeSession"/>.</summary>
public sealed partial class PlayerView
{
    private void WireKaraoke()
    {
        App.Karaoke.Changed += RenderKaraoke;
        App.Updates.Restarting += App.Karaoke.Stop;
        Video.EngineReady += OnKaraokeEngineReady;
        Vm.PropertyChanged += OnKaraokeSongChanged;
        KaraokeStripHost.ActionRequested += StartOrCancelKaraoke;
        KaraokeStripHost.ModeRequested += mode => _ = App.Karaoke.SetModeAsync(mode);
        KaraokeStripHost.LevelRequested += level => _ = App.Karaoke.SetVocalLevelAsync(level);
        KaraokeStripHost.SettingsRequested += () => ScribeSettingsRequested?.Invoke(this, EventArgs.Empty);
        _ = App.Karaoke.SetPrivateAsync(_history.Private);
        RenderKaraoke();
    }

    private void OnKaraokeEngineReady(object? sender, EventArgs e)
    {
        if (_viewUnloaded || Video.Engine is not { } engine)
            return;
        App.Karaoke.Attach(() => engine.GetPropertyString("track-list"), command =>
        {
            try { engine.CommandAsync(command.ToArray()); }
            catch (MpvException) { Log.Warn("karaoke: the engine refused a command"); } // the message names the file
        });
        engine.LogMessageReceived += (level, prefix, text) =>
            DispatcherQueue.TryEnqueue(() => _ = App.Karaoke.EngineLogAsync(prefix, text.Trim()));
    }

    private void OnKaraokeSongChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(PlayerViewModel.HasMedia) or nameof(PlayerViewModel.VideoWidth)
            or nameof(PlayerViewModel.MediaTitle))
        {
            bool song = Vm.HasMedia && Vm.VideoWidth <= 0 && IsCurrentAudio();
            _ = App.Karaoke.ObserveAsync(song ? _currentPath : null, song ? Vm.MediaTitle : null, _history.Private);
        }
    }

    private void OnKaraokeClick(object sender, RoutedEventArgs e)
    {
        var view = App.Karaoke.View;
        if (view.State == KaraokeState.Ready)
            _ = App.Karaoke.SetModeAsync(view.IsOn ? KaraokeMode.Original : KaraokeMode.Instrumental);
        else
            StartOrCancelKaraoke();
    }

    private void StartOrCancelKaraoke() =>
        _ = App.Karaoke.View.CanCancel ? App.Karaoke.CancelAsync() : App.Karaoke.StartAsync();

    private void RenderKaraoke()
    {
        if (_viewUnloaded)
            return;
        var view = App.Karaoke.View;
        KaraokeButton.Visibility = VisIf(view.State != KaraokeState.Unavailable);
        KaraokeButton.IsEnabled = !view.CanCancel;
        KaraokeButton.Content = view.IsOn ? "Original" : "Karaoke";
        ToolTipService.SetToolTip(KaraokeButton, view switch
        {
            { IsOn: true } => "Play the song with its voice",
            { State: KaraokeState.Idle, Detail: { } detail } => detail,
            _ => "Play the song without its voice",
        });
        KaraokeStripHost.Show(view);
        _lyrics.SetKaraoke(App.Karaoke.Lyrics?.Path, App.Karaoke.Lyrics?.Text);
    }

    /// <summary>A track of the file was picked from the list. While karaoke plays that means the original; once the audio
    /// goes through its filter graph, the engine cannot switch tracks in any other way.</summary>
    private static bool LeavesTrackToKaraoke()
    {
        var view = App.Karaoke.View;
        if (view.IsOn)
            _ = App.Karaoke.SetModeAsync(KaraokeMode.Original);
        return view.IsOn || view.AudioGraph is not null;
    }

    /// <summary>The next file must not start with the number of a karaoke track.</summary>
    private void ForgetKaraokeTrack()
    {
        if (App.Karaoke.TakeTouchedAudio())
            Vm.SetAudioAuto();
    }

    private void CloseKaraoke()
    {
        App.Karaoke.Changed -= RenderKaraoke;
        App.Updates.Restarting -= App.Karaoke.Stop;
        Vm.PropertyChanged -= OnKaraokeSongChanged;
        App.Karaoke.Dispose();
    }
}
