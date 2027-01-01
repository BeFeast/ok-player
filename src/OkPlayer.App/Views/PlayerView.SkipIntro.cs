using System;
using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Input;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.Views;

public sealed partial class PlayerView
{
    private const double SkipIntroEdge = 24;
    private readonly SkipIntroOffer _skipIntro = new(JellyfinMedia.SkipIntro);
    private readonly DispatcherQueueTimer _skipIntroPoll;
    private readonly DispatcherQueueTimer _skipIntroClickShield;

    [DllImport("user32.dll")]
    private static extern uint GetDoubleClickTime();

    private string? SkipIntroLocation =>
        Vm.HasMedia && JellyfinPlayback.IsStream(_currentPath) && !JellyfinPlayback.IsSong(_currentPath)
            ? _currentPath : null;

    private bool PlaceSkipIntro()
    {
        if (!OnVideo || InMiniPlayer || _loading || Vm.IsScrubbing)
            return false;

        double right = SkipIntroEdge + Math.Max(
            ChaptersPanel.Visibility == Visibility.Visible ? ChaptersPanel.Width : 0,
            InFocusHost.Visibility == Visibility.Visible ? InFocusHost.Width + InFocusHost.Margin.Right : 0);
        double raised = 1 - SubtitleLift.ApplyToPosition(App.Settings.Current.SubtitlePosition, ComputeOscLift()) / 100;
        double bottom = Math.Max(OscClearanceDip + 10, ActualHeight * Math.Min(0.7, raised + 0.17));
        if (right + SkipIntroButton.Width + SkipIntroEdge > ActualWidth ||
            bottom + SkipIntroButton.Height + SkipIntroEdge > ActualHeight)
            return false;

        SkipIntroButton.Margin = new Thickness(0, 0, right, bottom);
        return true;
    }

    private void UpdateSkipIntro()
    {
        // Keep the core current even when another surface covers the video.
        bool offered = _skipIntro.Poll(SkipIntroLocation, Vm.Position, Vm.Duration);
        if (_skipIntroClickShield.IsRunning)
        {
            if (!OnVideo || InMiniPlayer || _loading)
                SkipIntroButton.Visibility = Visibility.Collapsed;
            return;
        }

        SkipIntroButton.Opacity = 1;
        SkipIntroButton.Visibility = offered && PlaceSkipIntro() ? Visibility.Visible : Visibility.Collapsed;
    }

    private bool TrySkipIntro()
    {
        if (_skipIntroClickShield.IsRunning || SkipIntroButton.Visibility != Visibility.Visible ||
            SkipIntroLocation is not { } location || !PlaceSkipIntro())
            return false;

        double? target = _skipIntro.Press(location, Vm.Position, Vm.Duration);
        if (target is null)
        {
            UpdateSkipIntro();
            return false;
        }

        // Keep the old hit target in place for the rest of a double click so it cannot reach the video.
        SkipIntroButton.Opacity = 0;
        _skipIntroClickShield.Interval = TimeSpan.FromMilliseconds(GetDoubleClickTime() + 100);
        _skipIntroClickShield.Start();
        Vm.SeekToSeconds(target.Value, exact: true);
        return true;
    }

    private void OnSkipIntroClick(object sender, RoutedEventArgs e) => TrySkipIntro();

    private void OnSkipIntroDoubleTapped(object sender, DoubleTappedRoutedEventArgs e) => e.Handled = true;
}
