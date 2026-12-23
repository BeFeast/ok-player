using System;
using System.IO;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;
using OkPlayer.Mpv;

namespace OkPlayer.App.Views;

/// <summary>Jellyfin: the account, its window, and playing what the viewer picks there.</summary>
public sealed partial class PlayerView
{
    private MpvContext? _jellyfinEngine; // the engine that has the okpjellyfin:// protocol

    /// <summary>
    /// Whether the engine can open the <c>okpjellyfin://</c> location a Play request returns. Its bytes come from
    /// the shared core through a libmpv stream protocol, which the first question adds to the engine. False
    /// without an engine, or with an okp-ffi that is missing or too old: then no stream is asked for.
    /// </summary>
    private bool EngineOpensJellyfin()
    {
        if (Video.Engine is not { } engine)
            return false;
        if (engine == _jellyfinEngine)
            return true;
        string? problem = null;
        if (!engine.AddStreamProtocol((mpv, add) => JellyfinStreamProtocol.TryAdd(mpv, add, out problem)))
        {
            Log.Warn($"jellyfin: the engine cannot play streams ({problem ?? "it is closed"})");
            return false;
        }
        _jellyfinEngine = engine;
        return true;
    }

    // The account outlives its window: closing the session would stop what is playing from it.
    private JellyfinService? _jellyfin;
    private JellyfinWindow? _jellyfinWindow;

    private void OnJellyfinClick(object sender, RoutedEventArgs e)
    {
        if (_jellyfinWindow is null)
        {
            _jellyfin ??= new JellyfinService(
                () => new CoreJellyfinTransport(),
                new JellyfinSessionFile(Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "OkPlayer")),
                () => _history.Private, Log.Step);
            var window = new JellyfinWindow(_jellyfin, EngineOpensJellyfin);
            window.PlayRequested += PlayJellyfin;
            window.Closed += (_, _) => _jellyfinWindow = null;
            _jellyfinWindow = window;
        }
        _jellyfinWindow.Activate();
    }

    private void PlayJellyfin(JellyfinPlayback playback)
    {
        OpenMedia(playback.Stream);
        if (_currentPath != playback.Stream)
            return; // it did not open, and the viewer has been told
        LoadingName.Text = playback.Title; // instead of the location
        Vm.ApplyNfoTitle(playback.Title);
        if (playback.Start > 0 && App.Settings.Current.ResumePlayback)
            _resumeTarget = playback.Start;
    }

    private void CloseJellyfin()
    {
        _jellyfinWindow?.Close();
        _jellyfin?.Dispose();
        _jellyfin = null;
    }
}
