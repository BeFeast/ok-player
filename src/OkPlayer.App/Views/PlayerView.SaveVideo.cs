using System;
using Microsoft.UI.Xaml;
using OkPlayer.App.Services;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>Save Video: keep the online video that plays, or one from History, as a file.</summary>
public sealed partial class PlayerView
{
    private VideoSave _saveVideo = null!; // from the constructor on

    /// <summary>For the menus, which ask again whenever something opens or closes.</summary>
    private bool CanSaveVideo(bool hasMedia) => hasMedia && VideoSave.IsWebAddress(_currentPath);

    /// <summary>Create it with the player: an interrupted save of an earlier start has left files to remove.</summary>
    private void WireSaveVideo()
    {
        _saveVideo = new VideoSave(
            AppFolder(Environment.SpecialFolder.ApplicationData), () => SaveTools.Find(_youTubeTools.Paths(), FfmpegRunner.FindFile()),
            () => _history.Private, Log.Warn);
        _saveVideo.Changed += SaveVideoHost.Show;
        _saveVideo.Notice += ShowToast;
        SaveVideoHost.CancelRequested += () => _ = _saveVideo.CancelAsync();
        HistorySurface.SaveVideoRequested += SaveVideoFromHistory;
        App.Updates.Restarting += _saveVideo.Stop;
    }

    private void OnSaveVideoClick(object sender, RoutedEventArgs e)
    {
        if (_currentPath is not { } url || !CanSaveVideo(Vm.HasMedia))
            return;
        YouTubeVideo? page = _youTubeVideo?.WatchUrl == url ? _youTubeVideo : null;
        SaveVideo(new VideoToSave(url, _youTubeVideo?.Title ?? Vm.MediaTitle, _youTubeVideo?.IsLive == true, page));
    }

    private void SaveVideoFromHistory(HistoryRow row) => SaveVideo(new VideoToSave(row.Path, row.Title, Live: false));

    private async void SaveVideo(VideoToSave video)
    {
        try
        {
            await _saveVideo.RunAsync(video, PickVideoFile);
        }
        catch (Exception ex) { Log.Warn($"save video: {ex.GetType().Name}"); }
    }

    private string? PickVideoFile(string suggestedName, string extension, string? problem) => Win32SaveDialog.PickSavePath(
        Microsoft.UI.Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId),
        suggestedName, $"{extension.ToUpperInvariant()} video", extension, offerReplace: false,
        title: problem ?? "Save Video");

    private void CloseSaveVideo()
    {
        App.Updates.Restarting -= _saveVideo.Stop;
        _saveVideo.Dispose();
    }
}
