using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>Export Clip over the player: choose a range and a format, pick a file, watch the export. It works on
/// the file that was open when the dialog was.</summary>
public sealed partial class ClipExportDialog : ContentDialog
{
    private readonly string _source;
    private readonly double _duration;
    private readonly ClipRange _initial;
    private readonly bool _ready; // the controls exist: InitializeComponent already raises their events
    private bool _picking;
    private CancellationTokenSource? _cancel; // set while an export runs
    private UnfinishedFile? _unfinished; // of that export
    private string? _saved;

    public ClipExportDialog(string source, double duration, double position, double? loopA, double? loopB)
    {
        (_source, _duration) = (source, duration);
        _initial = ClipExport.DefaultRange(loopA, loopB, position, duration);
        InitializeComponent();
        SourceText.Text = $"{Path.GetFileName(source)} \u00B7 {ClipExport.FormatTime(Math.Floor(duration))}";
        LoopButton.Visibility = Show(loopA is not null && loopB is not null);
        FormatButtons.Visibility = AudioBox.Visibility = Show(!MediaFormats.IsAudio(source)); // sound only: nothing to choose
        FillRange();
        _ready = true;
        Sync();
    }

    /// <summary>The app is closing: stop ffmpeg and remove the unfinished file. All on this thread: the export needs one of
    /// the pool to do that, which may come too late.</summary>
    public void Stop()
    {
        if (_unfinished is not { } unfinished)
            return;
        _cancel?.Cancel();
        PlayerTools.EndAll();
        unfinished.RemoveAtClose(TimeSpan.FromSeconds(6));
    }

    private ClipFormat Format => FormatButtons.SelectedIndex == 1 ? ClipFormat.Gif : ClipFormat.Video;

    private void FillRange()
    {
        StartBox.Text = ClipExport.FormatTime(_initial.Start);
        EndBox.Text = ClipExport.FormatTime(_initial.End);
    }

    private void OnUseLoop(object sender, RoutedEventArgs e) => FillRange();

    private void OnRangeChanged(object sender, TextChangedEventArgs e) => OnEdited();

    private void OnFormatChanged(object sender, SelectionChangedEventArgs e) => OnEdited();

    private void OnEdited()
    {
        if (!_ready || _cancel is not null)
            return;
        Outcome.IsOpen = false; // it was about the previous choice
        Sync();
    }

    private void Sync()
    {
        bool running = _cancel is not null;
        ClipCheck check = ClipExport.CheckText(StartBox.Text, EndBox.Text, _duration);
        foreach (Control control in new Control[] { StartBox, EndBox, LoopButton, FormatButtons })
            control.IsEnabled = !running;
        AudioBox.IsEnabled = !running && Format == ClipFormat.Video;
        HintText.Text = check.Range is { } range ? $"Clip duration: {ClipExport.FormatDuration(range.Duration)}" : check.Problem;
        ProgressPanel.Visibility = Show(running);
        IsPrimaryButtonEnabled = !running && !_picking && check.Range is not null;
        CloseButtonText = running ? "Cancel export" : "Close";
    }

    private void OnExportClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        args.Cancel = true; // the outcome is shown here
        if (_picking || _cancel is not null)
            return;
        _picking = true;
        // The save dialog runs its own message loop; let this click finish first.
        DispatcherQueue.TryEnqueue(async () => await ExportAsync());
    }

    private async Task ExportAsync()
    {
        ClipFormat format = Format;
        ClipCheck check = ClipExport.CheckText(StartBox.Text, EndBox.Text, _duration);
        string? destination = null;
        if (check.Range is { } chosen)
        {
            destination = Win32SaveDialog.PickSavePath(
                Microsoft.UI.Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId),
                ClipExport.SuggestedName(Path.GetFileNameWithoutExtension(_source), chosen, format),
                format == ClipFormat.Gif ? "Animated GIF" : "MP4 video", ClipExport.Extension(format));
        }
        _picking = false;
        if (check.Range is not { } range || destination is null)
        {
            Sync();
            return;
        }

        using var cancel = new CancellationTokenSource();
        _cancel = cancel;
        _saved = null;
        Outcome.IsOpen = false;
        ShowProgress(default);
        Sync();
        try
        {
            var request = new ClipRequest(_source, _duration, range, format, AudioBox.IsChecked == true, destination);
            var progress = new Progress<ClipProgress>(ShowProgress);
            var unfinished = new UnfinishedFile();
            _unfinished = unfinished;
            ClipResult result = await Task.Run(() =>
                ClipExportJob.RunAsync(request, FfmpegRunner.RunAsync, progress, cancel.Token, unfinished));
            _saved = result.Path;
            ShowOutcome(InfoBarSeverity.Success, $"Exported {ClipExport.FormatDuration(result.Duration)} clip", Path.GetFileName(result.Path));
        }
        catch (OperationCanceledException)
        {
            ShowOutcome(InfoBarSeverity.Informational, "Export canceled", "Nothing was saved.");
        }
        catch (ClipExportException ex)
        {
            Log.Warn($"export clip failed: {ex.InnerException?.GetType().Name ?? "refused"}");
            ShowOutcome(InfoBarSeverity.Error, "Clip export failed", ex.Message);
        }
        finally
        {
            _cancel = null;
            _unfinished = null;
            Sync();
        }
    }

    private void ShowProgress(ClipProgress progress)
    {
        if (_cancel is not { IsCancellationRequested: false })
            return;
        Meter.Value = progress.Fraction;
        ProgressText.Text = progress.Verifying ? "Checking the clip\u2026" : $"Exporting clip\u2026 {progress.Fraction * 100:0}%";
    }

    private void ShowOutcome(InfoBarSeverity severity, string title, string message)
    {
        (Outcome.Severity, Outcome.Title, Outcome.Message) = (severity, title, message);
        RevealButton.Visibility = Show(_saved is not null);
        Outcome.IsOpen = true;
    }

    // Close, Escape: while an export runs they cancel it and the dialog stays to say so.
    private void OnClosing(ContentDialog sender, ContentDialogClosingEventArgs args)
    {
        if (_picking)
            args.Cancel = true;
        if (_cancel is not { } cancel)
            return;
        args.Cancel = true;
        ProgressText.Text = "Canceling export\u2026";
        cancel.Cancel();
    }

    private void OnReveal(object sender, RoutedEventArgs e)
    {
        if (_saved is not { } path)
            return;
        try
        {
            Process.Start(new ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"/select,\"{path}\"",
                UseShellExecute = true,
            });
        }
        catch (Exception ex) { Log.Warn($"export clip: Explorer did not open ({ex.GetType().Name})"); }
    }

    private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
}
