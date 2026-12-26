using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.App;

/// <summary>Send to Scribe for one local file. The window belongs to the file it was opened for. Closing it while
/// a send runs only hides it: the work goes on and a toast in the player tells how it ended.</summary>
public sealed partial class ScribeWindow : Window
{
    private static readonly string AudioDirectory = Path.Combine(Path.GetTempPath(), "OkPlayer", "scribe");

    private readonly int _audioStream;
    private readonly double _duration;
    private readonly Func<bool> _isPrivate;
    private CancellationTokenSource? _cancel;
    private UnfinishedFile? _unfinished; // the audio of what is being sent
    private string? _link;
    private bool _accepted; // Scribe has the audio: there is nothing left to cancel
    private bool _hidden;
    private bool _closed;

    /// <summary>The outcome of a send that ended while the window was hidden.</summary>
    public event Action<string>? FinishedHidden;
    public event Action? SettingsRequested;

    /// <summary>The file this window sends.</summary>
    public string MediaPath { get; }

    /// <summary>A send or the wait for its transcript is running.</summary>
    public bool Busy => _cancel is not null;

    public ScribeWindow(string mediaPath, int audioStream, double duration, Func<bool> isPrivate)
    {
        (MediaPath, _audioStream, _duration, _isPrivate) = (mediaPath, audioStream, duration, isPrivate);
        InitializeComponent();
        Title = "Send to Scribe";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(DragRegion);
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMaximizable = false;
            p.IsMinimizable = false;
        }
        ResizeForDpi();
        MediaText.Text = $"{Path.GetFileName(mediaPath)} \u00B7 {TimeCode.Format(duration)}";
        ApplyTheme();
        App.Settings.Changed += ApplyTheme;
        ScribeConnection.Changed += Sync;
        AppWindow.Closing += (_, e) =>
        {
            if (!Busy)
                return;
            e.Cancel = true;
            Hide();
        };
        Closed += (_, _) =>
        {
            _closed = true;
            App.Settings.Changed -= ApplyTheme;
            ScribeConnection.Changed -= Sync;
            _cancel?.Cancel();
        };
        Sync();
    }

    /// <summary>Bring the window back, also after it was hidden.</summary>
    public void Present()
    {
        _hidden = false;
        AppWindow.Show();
        Activate();
    }

    /// <summary>A private session starts: stop a send that Scribe has not accepted, and stop asking about one
    /// that it has.</summary>
    public void CancelSending() => _cancel?.Cancel();

    /// <summary>The player exits.</summary>
    public void Shutdown()
    {
        StopSending();
        Close();
    }

    /// <summary>Stop, so that neither ffmpeg nor the extracted audio stays. All on this thread: the send needs one of the pool
    /// for it, which may come too late. Touches nothing of the window, so it may run on any thread while the UI thread is
    /// stuck.</summary>
    public void StopSending()
    {
        if (_unfinished is not { } unfinished)
            return;
        _cancel?.Cancel();
        PlayerTools.EndAll();
        unfinished.RemoveAtClose(TimeSpan.FromSeconds(2));
    }

    private void Hide()
    {
        _hidden = true;
        AppWindow.Hide();
    }

    private void ApplyTheme() => AccentManager.ApplyTo(this);

    private void Sync()
    {
        if (_closed)
            return;
        bool configured = ScribeConnection.Server.Length > 0;
        ServerText.Text = configured
            ? $"Server: {ScribeConnection.Server}"
            : "Set your Scribe server first.";
        SettingsLink.IsEnabled = !Busy;
        ProgressPanel.Visibility = Busy ? Visibility.Visible : Visibility.Collapsed;
        StopButton.Visibility = Busy && !_accepted ? Visibility.Visible : Visibility.Collapsed;
        OpenButton.Visibility = _link is not null ? Visibility.Visible : Visibility.Collapsed;
        SendButton.Visibility = !Busy && _link is null ? Visibility.Visible : Visibility.Collapsed;
        SendButton.IsEnabled = configured;
    }

    private async void OnSend(object sender, RoutedEventArgs e)
    {
        if (Busy)
            return;
        using var cancel = new CancellationTokenSource();
        _cancel = cancel;
        _accepted = false;
        Notice.IsOpen = false;
        StopButton.IsEnabled = true;
        ShowProgress("Checking the server\u2026", null);
        Sync();
        try
        {
            using ScribeClient client = await ScribeConnection.ConnectAsync(cancel.Token);
            var send = new ScribeSend(client, ExtractAsync, _isPrivate);
            var progress = new Progress<ScribeProgress>(p => OnProgress(p, client.Origin, cancel));
            var unfinished = new UnfinishedFile();
            _unfinished = unfinished;
            ScribeJob job = await Task.Run(() => send.RunAsync(_duration, AudioDirectory, progress, cancel.Token, unfinished));
            _link = job.TranscriptId is { } id ? client.TranscriptUrl(id) : client.Origin;
            Finish(InfoBarSeverity.Success, job switch
            {
                { TranscriptId: not null } => "The transcript is ready",
                { Status: "done" } => "Scribe finished this file",
                _ => "Sent to Scribe",
            }, job.TranscriptId is null && job.Status != "done"
                ? "The transcript appears in the Scribe library when it is done." : "");
        }
        catch (OperationCanceledException)
        {
            Finish(InfoBarSeverity.Warning, "Not sent", "Sending to Scribe was canceled.");
        }
        catch (ScribeException ex)
        {
            bool uncertain = ScribeClient.IsUncertainOutcome(ex.Message);
            Finish(
                uncertain ? InfoBarSeverity.Warning : InfoBarSeverity.Error,
                uncertain
                    ? "Check Scribe before sending again"
                    : _accepted
                        ? "Scribe did not finish this file"
                        : "This file was not sent",
                ex.Message);
        }
        catch (Exception ex)
        {
            Log.Step($"scribe: send failed ({ex.GetType().Name})"); // type only: a message may name the file
            Finish(InfoBarSeverity.Error, "This file was not sent", "Something went wrong. Try again.");
        }
    }

    private void OnProgress(ScribeProgress progress, string origin, CancellationTokenSource owner)
    {
        if (_closed || !ReferenceEquals(_cancel, owner)) // a report queued before the send ended
            return;
        switch (progress.Stage)
        {
            case ScribeStage.Extracting:
                ShowProgress("Extracting the audio of this file\u2026", null);
                break;
            case ScribeStage.Uploading:
                ShowProgress($"Sending the audio to Scribe\u2026 {(int)(progress.Fraction * 100)}%", progress.Fraction);
                break;
            case ScribeStage.Accepted:
                _accepted = true;
                _link = origin;
                ShowNotice(InfoBarSeverity.Success, "Sent to Scribe",
                    "You can close this window. Scribe keeps working and the transcript appears in its library.");
                _ = ScribeConnection.RememberAddressAsync();
                break;
            case ScribeStage.Transcribing when progress.Job is { } job:
                ShowProgress($"Scribe job {job.Id}: {job.Status}\u2026", null);
                break;
        }
        Sync();
    }

    private void Finish(InfoBarSeverity severity, string title, string detail)
    {
        _cancel = null;
        _unfinished = null;
        if (_closed)
            return;
        ShowNotice(severity, title, detail);
        Sync();
        if (_hidden)
            FinishedHidden?.Invoke($"Scribe: {title}");
    }

    private void ShowProgress(string text, double? fraction)
    {
        ProgressText.Text = text;
        Progress.IsIndeterminate = fraction is null;
        Progress.Value = fraction ?? 0;
    }

    private void ShowNotice(InfoBarSeverity severity, string title, string detail)
    {
        Notice.Severity = severity;
        Notice.Title = title;
        Notice.Message = detail;
        Notice.IsOpen = true;
    }

    private async Task ExtractAsync(string outputPath, CancellationToken ct)
    {
        if (!FfmpegRunner.IsAvailable)
            throw new ScribeException("ffmpeg is missing. Reinstall OK Player to send files to Scribe.");
        try
        {
            await FfmpegRunner.RunAsync(ScribeSend.FfmpegArguments(MediaPath, _audioStream, outputPath),
                TimeSpan.FromHours(1), ct).ConfigureAwait(false);
        }
        catch (FfmpegException)
        {
            Log.Step("scribe: audio extraction failed"); // ffmpeg's own text names the file
            throw new ScribeException("Could not extract the audio of this file.");
        }
    }

    private void OnStop(object sender, RoutedEventArgs e)
    {
        StopButton.IsEnabled = false;
        ShowProgress("Canceling\u2026", null);
        CancelSending();
    }

    private void OnOpen(object sender, RoutedEventArgs e)
    {
        if (_link is not { } link)
            return;
        try { Process.Start(new ProcessStartInfo(link) { UseShellExecute = true }); }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            ShowNotice(InfoBarSeverity.Error, "Could not open the browser", link);
        }
    }

    private void OnClose(object sender, RoutedEventArgs e)
    {
        if (Busy)
            Hide(); // Close() from code skips AppWindow.Closing
        else
            Close();
    }

    private void OnSettings(object sender, RoutedEventArgs e) => SettingsRequested?.Invoke();

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ResizeForDpi()
    {
        uint dpi = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this));
        double scale = dpi > 0 ? dpi / 96.0 : 1;
        AppWindow.Resize(new Windows.Graphics.SizeInt32((int)Math.Round(520 * scale), (int)Math.Round(400 * scale)));
    }
}
