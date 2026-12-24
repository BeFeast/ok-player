using System;
using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>Shows a running save, and afterwards the way to the file.</summary>
public sealed partial class SaveVideoCard : UserControl
{
    private string? _saved;

    public event Action? CancelRequested;

    public SaveVideoCard() => InitializeComponent();

    /// <summary>Null hides the card.</summary>
    public void Show(VideoSaveState? state)
    {
        Visibility = VisIf(state is not null);
        if (state is null)
            return;
        _saved = state.SavedPath;
        FileText.Text = state.Title;
        ToolTipService.SetToolTip(FileText, state.Title);
        StageText.Text = state.Text;
        Meter.IsIndeterminate = state.Fraction is null;
        Meter.Value = state.Fraction ?? 0;
        Meter.Visibility = CancelButton.Visibility = VisIf(state.Phase == VideoSavePhase.Running);
        CancelButton.IsEnabled = state.CanCancel;
        RevealButton.Visibility = VisIf(_saved is not null);
        CloseButton.Visibility = VisIf(state.Phase != VideoSavePhase.Running);
        AutomationProperties.SetName(this, $"{FileText.Text}: {StageText.Text}");
    }

    private void OnCancel(object sender, RoutedEventArgs e) => CancelRequested?.Invoke();

    private void OnClose(object sender, RoutedEventArgs e) => Show(null);

    private void OnReveal(object sender, RoutedEventArgs e)
    {
        try
        {
            Process.Start(new ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"/select,\"{_saved}\"",
                UseShellExecute = true,
            });
        }
        catch (Exception ex) { Log.Warn($"save video: Explorer did not open ({ex.GetType().Name})"); }
    }

    private static Visibility VisIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
}
