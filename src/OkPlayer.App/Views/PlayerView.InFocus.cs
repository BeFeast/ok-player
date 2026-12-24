using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Linq;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.App.Views;

/// <summary>In Focus: who and what is in the current scene, shown over the video.</summary>
public sealed partial class PlayerView
{
    private InFocusSession? _inFocus; // while the panel is open
    private bool _inFocusWired;

    /// <summary>Trailers, similar films and facts of a Jellyfin stream. Null until a Jellyfin account supplies
    /// them; then the panel leaves these parts out.</summary>
    internal IFilmPageSource? FilmPages { get; set; }

    private void OnInFocusClick(object sender, RoutedEventArgs e) => ToggleInFocus();

    private void ToggleInFocus()
    {
        string? path = _currentPath;
        switch (InFocusToggles.Decide(_inFocus is not null, Vm.HasMedia && path is not null, IsCurrentAudio(), CurrentPage, InMiniPlayer))
        {
            case InFocusToggle.Close: CloseInFocus(); return;
            case InFocusToggle.NoFilm: ShowToast("Open a film first"); return;
            case InFocusToggle.NotVideo: ShowToast("In Focus is for video"); return;
            case InFocusToggle.NotOnVideoPage: ShowToast("Return to the video to use In Focus"); return;
            case InFocusToggle.MiniPlayer: ShowToast("In Focus doesn't fit the mini player"); return;
        }
        WireInFocus();
        if (_panelOpen)
            TogglePanel(); // the two panels share the right edge
        var session = new InFocusSession(new InFocusCore(), () => _history.Private, Log.Step, FilmPages);
        _inFocus = session;
        session.Open(new InFocusMedia(path!, Vm.Duration), Vm.Position, PlaysOriginalAudio(), InFocusChapters());
        InFocusHost.Attach(session);
        InFocusHost.Visibility = Visibility.Visible;
        Vm.PropertyChanged += OnInFocusVmChanged;
    }

    private void CloseInFocus()
    {
        if (_inFocus is not { } session)
            return;
        _inFocus = null;
        Vm.PropertyChanged -= OnInFocusVmChanged;
        InFocusHost.Detach();
        InFocusHost.Visibility = Visibility.Collapsed;
        session.Dispose();
    }

    private void WireInFocus()
    {
        if (_inFocusWired)
            return;
        _inFocusWired = true;
        InFocusHost.CloseRequested += CloseInFocus;
        InFocusHost.SeekRequested += Vm.SeekToSeconds;
        InFocusHost.LinkRequested += OpenInFocusLink;
        PrivateModeToggle.Click += (_, _) => _inFocus?.PrivateChanged(); // runs after OnPrivateModeClick
        MiniPlayerRequested += (_, _) => CloseInFocus(); // it would cover the whole mini player
    }

    private void OnInFocusVmChanged(object? sender, PropertyChangedEventArgs e)
    {
        switch (e.PropertyName)
        {
            case nameof(PlayerViewModel.HasMedia) when !Vm.HasMedia: // closed, or another file is opening
                CloseInFocus();
                break;
            case nameof(PlayerViewModel.Position):
            case nameof(PlayerViewModel.CurrentChapterIndex):
                _inFocus?.Update(Vm.Position, PlaysOriginalAudio(), InFocusChapters());
                break;
        }
    }

    private bool PlaysOriginalAudio() => Vm.AudioTracks.Any(track => track.Selected && !track.External);

    private IReadOnlyList<FilmChapter> InFocusChapters() =>
        [.. Vm.Chapters.Select(chapter => new FilmChapter(chapter.Title, chapter.Time))];

    private void OpenInFocusLink(ExternalLink link)
    {
        try
        {
            if (!link.Open(_history.Private, address => Process.Start(new ProcessStartInfo(address) { UseShellExecute = true })))
                ShowToast("Private session: web pages stay closed");
        }
        catch (Exception e) when (e is Win32Exception or InvalidOperationException)
        {
            ShowToast("Couldn't open the browser");
        }
    }
}
