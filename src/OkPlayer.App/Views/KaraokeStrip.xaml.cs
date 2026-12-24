using System;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>Shows a <see cref="KaraokeView"/> and passes on what the viewer asks for. The words are the core's.</summary>
public sealed partial class KaraokeStrip : UserControl
{
    private bool _showing; // the controls are being set, not moved by the viewer
    private KaraokeMode _mode;

    /// <summary>Cancel, or try again.</summary>
    public event Action? ActionRequested;

    public event Action<KaraokeMode>? ModeRequested;

    /// <summary>In percent.</summary>
    public event Action<int>? LevelRequested;

    /// <summary>To name a service.</summary>
    public event Action? SettingsRequested;

    public KaraokeStrip() => InitializeComponent();

    public void Show(KaraokeView view)
    {
        Visibility = VisIf(view.HasStory);
        if (!view.HasStory)
            return;
        bool ready = view.State == KaraokeState.Ready;
        _mode = view.Mode;
        TitleText.Text = view.Message ?? "Karaoke";
        DetailText.Text = view.Detail ?? string.Empty;
        DetailText.Visibility = VisIf(!string.IsNullOrEmpty(view.Detail));
        Meter.Visibility = VisIf(view.CanCancel);
        Meter.IsIndeterminate = view.CanCancel && view.Progress is null;
        Meter.Value = view.Progress ?? 0;
        ActionButton.Content = view.CanCancel ? "Cancel" : "Try again";
        ActionButton.Visibility = VisIf(view.CanCancel || view.CanStart);
        SettingsButton.Visibility = VisIf(view.State == KaraokeState.Failed && !view.Configured);
        ModeButtons.Visibility = VisIf(ready);
        MarkMode();
        VoiceRow.Visibility = VisIf(ready && view.BlendNote is null);
        VoiceNote.Visibility = VisIf(view.BlendNote is not null);
        VoiceNote.Text = view.BlendNote ?? string.Empty;
        VoiceSlider.IsEnabled = view.CanBlend;
        if (VoiceSlider.FocusState != FocusState.Pointer) // else the viewer holds it, and it is ahead of the core
        {
            _showing = true;
            VoiceSlider.Value = view.VocalLevel;
            _showing = false;
            VoiceText.Text = $"{view.VocalLevel}%";
        }
    }

    /// <summary>A click has switched the button by itself; only the core says which audio plays.</summary>
    private void MarkMode()
    {
        OriginalButton.IsChecked = _mode == KaraokeMode.Original;
        InstrumentalButton.IsChecked = _mode == KaraokeMode.Instrumental;
    }

    private void OnOriginal(object sender, RoutedEventArgs e) => AskFor(KaraokeMode.Original);

    private void OnInstrumental(object sender, RoutedEventArgs e) => AskFor(KaraokeMode.Instrumental);

    private void AskFor(KaraokeMode mode)
    {
        MarkMode();
        ModeRequested?.Invoke(mode);
    }

    private void OnVoiceChanged(object sender, RangeBaseValueChangedEventArgs e)
    {
        if (_showing || VoiceText is null) // the first value comes while the XAML is read
            return;
        int level = (int)Math.Round(e.NewValue);
        VoiceText.Text = $"{level}%";
        LevelRequested?.Invoke(level);
    }

    private void OnAction(object sender, RoutedEventArgs e) => ActionRequested?.Invoke();

    private void OnSettings(object sender, RoutedEventArgs e) => SettingsRequested?.Invoke();

    private static Visibility VisIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
}
