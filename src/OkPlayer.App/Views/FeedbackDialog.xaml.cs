using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI;
using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Imaging;
using OkPlayer.App.Services;
using OkPlayer.Core.Feedback;
using OkPlayer.Core.Ffi;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Pickers;
using Windows.Storage.Streams;
using Windows.System;
using Windows.UI.Core;

namespace OkPlayer.App.Views;

/// <summary>Send Feedback over the player. It shows a <see cref="FeedbackSession"/> and hands it what the viewer
/// enters.</summary>
public sealed partial class FeedbackDialog : ContentDialog
{
    private readonly FeedbackSession _session;
    private bool _filled;
    private byte[]? _shown;

    private FeedbackDialog(FeedbackSession session)
    {
        _session = session;
        InitializeComponent();
        _session.Changed += Sync;
        Closed += (_, _) => _session.Changed -= Sync;
    }

    /// <summary>Open the dialog over <paramref name="player"/> and wait until it closes.</summary>
    public static async Task ShowAsync(FrameworkElement player, bool hasMedia, bool loading, bool paused, Func<bool> isPrivate)
    {
        var window = AppWindow.GetFromWindowId(player.XamlRoot.ContentIslandEnvironment.AppWindowId);
        var session = new FeedbackSession(
            // The profile directory that settings and history use.
            new CoreFeedbackOutbox(Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OkPlayer")),
            FeedbackDetails.Metadata(App.AppVersion, App.GitSha, Environment.OSVersion.Version,
                RuntimeInformation.ProcessArchitecture, App.ReleaseChannel),
            FeedbackDetails.Diagnostics(hasMedia, loading, paused,
                window?.Presenter.Kind == AppWindowPresenterKind.FullScreen, player.ActualWidth, player.ActualHeight),
            isPrivate, Log.Warn);
        var dialog = new FeedbackDialog(session) { XamlRoot = player.XamlRoot, RequestedTheme = player.ActualTheme };
        Task opening = session.OpenAsync();
        await dialog.ShowAsync();
        await opening;
    }

    private void Sync()
    {
        FeedbackState state = _session.State;
        if (state == FeedbackState.Discarded)
        {
            Hide();
            return;
        }
        if (state == FeedbackState.Editing && !_filled)
            Fill();

        bool editing = state == FeedbackState.Editing;
        OpeningRing.IsActive = state == FeedbackState.Opening;
        OpeningRing.Visibility = Show(state == FeedbackState.Opening);
        Form.Visibility = Show(editing || _session.Busy);
        foreach (Control control in new Control[] { KindBox, DescriptionBox, NameBox, AttachButton, RemoveButton })
            control.IsEnabled = editing;
        DiagnosticsBox.IsEnabled = editing && !_session.IsPrivate;
        PrivateNote.Visibility = Show(_session.IsPrivate);

        if (!ReferenceEquals(_shown, _session.Screenshot))
            _ = ShowThumbnailAsync(_session.Screenshot);
        ThumbnailFrame.Visibility = RemoveButton.Visibility = Show(_session.Screenshot is not null);

        StatusText.Text = _session.Status;
        StatusText.Visibility = Show(_session.Status.Length > 0);
        Title = state == FeedbackState.Unavailable ? "Feedback is unavailable" : "Send Feedback";
        PrimaryButtonText = state switch
        {
            FeedbackState.Editing or FeedbackState.Sending or FeedbackState.Discarding =>
                _session.HasSavedReport ? "Retry" : "Send",
            FeedbackState.Sent => "Open Issue",
            _ => "", // no button
        };
        IsPrimaryButtonEnabled = !_session.Busy;
        SecondaryButtonText = _session.HasSavedReport ? "Discard Saved Report" : "";
        IsSecondaryButtonEnabled = editing;
        DefaultButton = PrimaryButtonText.Length > 0 ? ContentDialogButton.Primary : ContentDialogButton.Close;
    }

    private void Fill()
    {
        _filled = true;
        DescriptionBox.Text = _session.Text;
        NameBox.Text = _session.ReporterName;
        KindBox.SelectedIndex = _session.Kind == FeedbackKind.Feature ? 1 : 0;
        DiagnosticsBox.IsChecked = _session.IncludeDiagnostics;
        PrivacyText.Text = _session.Privacy;
        // Focus works only after the form that this state reveals is laid out.
        DispatcherQueue.TryEnqueue(() => DescriptionBox.Focus(FocusState.Programmatic));
    }

    private async void OnPrimary(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        args.Cancel = true; // the outcome is shown here
        if (_session.State == FeedbackState.Sent)
        {
            OpenIssue();
            return;
        }
        _session.Text = DescriptionBox.Text;
        _session.ReporterName = NameBox.Text;
        _session.Kind = KindBox.SelectedIndex == 1 ? FeedbackKind.Feature : FeedbackKind.Bug;
        // The box is locked in a private session, and its state there is not the viewer's choice.
        if (!_session.IsPrivate)
            _session.IncludeDiagnostics = DiagnosticsBox.IsChecked == true;
        await _session.SubmitAsync();
    }

    private async void OnDiscard(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        args.Cancel = true;
        await _session.DiscardAsync();
    }

    private void OnClosing(ContentDialog sender, ContentDialogClosingEventArgs args) => args.Cancel = _session.Busy;

    private void OpenIssue()
    {
        // The core accepts only an address in the project's own tracker.
        if (_session.Receipt?.IssueUrl is not { } url)
            return;
        try { Process.Start(new ProcessStartInfo(url) { UseShellExecute = true }); }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            _session.Notify($"Could not open the browser. {url}");
        }
    }

    private void OnRemove(object sender, RoutedEventArgs e) => _session.RemoveScreenshot();

    private async void OnAttach(object sender, RoutedEventArgs e)
    {
        try
        {
            var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.PicturesLibrary };
            WinRT.Interop.InitializeWithWindow.Initialize(picker,
                Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId));
            foreach (string extension in new[] { ".png", ".jpg", ".jpeg", ".bmp", ".webp" })
                picker.FileTypeFilter.Add(extension);
            if (await picker.PickSingleFileAsync() is not { } file)
                return;
            using IRandomAccessStream source = await file.OpenReadAsync();
            await AttachAsync(source);
        }
        catch (Exception ex)
        {
            Log.Warn($"feedback: attaching failed ({ex.GetType().Name})"); // its text may name the file
            _session.Notify("OK Player could not read this image.");
        }
    }

    // Before the text box, which would swallow Ctrl+V and paste nothing for an image.
    private async void OnFormPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.V || !IsDown(VirtualKey.Control) || IsDown(VirtualKey.Shift) || IsDown(VirtualKey.Menu))
            return;
        try
        {
            DataPackageView clipboard = Clipboard.GetContent();
            // Copied text wins: a browser selection offers both, and the field wants the words.
            if (!clipboard.Contains(StandardDataFormats.Bitmap) || clipboard.Contains(StandardDataFormats.Text))
                return;
            e.Handled = true;
            RandomAccessStreamReference bitmap = await clipboard.GetBitmapAsync();
            using IRandomAccessStream source = await bitmap.OpenReadAsync();
            await AttachAsync(source);
        }
        catch (Exception ex)
        {
            Log.Warn($"feedback: pasting failed ({ex.GetType().Name})");
            _session.Notify("Could not read the image from the clipboard.");
        }
    }

    private static bool IsDown(VirtualKey key) =>
        InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);

    private async Task AttachAsync(IRandomAccessStream source)
    {
        if (await FeedbackImage.EncodeAsync(source, FeedbackSession.MaxScreenshotBytes) is { } png)
            _session.Attach(png);
        else
            _session.Notify("The image is too large to send.");
    }

    private async Task ShowThumbnailAsync(byte[]? png)
    {
        _shown = png;
        Thumbnail.Source = null;
        if (png is null)
            return;
        try
        {
            using IRandomAccessStream stream = new MemoryStream(png).AsRandomAccessStream();
            var image = new BitmapImage { DecodePixelHeight = 108 };
            await image.SetSourceAsync(stream);
            if (ReferenceEquals(_shown, png))
                Thumbnail.Source = image;
        }
        catch (Exception ex)
        {
            Log.Warn($"feedback: no thumbnail ({ex.GetType().Name})");
        }
    }

    private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
}
