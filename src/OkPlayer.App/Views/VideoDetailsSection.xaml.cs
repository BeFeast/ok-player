using System;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.Core;
using Windows.ApplicationModel.DataTransfer;

namespace OkPlayer.App.Views;

/// <summary>The "Video details" card of Media information: the public facts of a YouTube video and its link.
/// Collapsed for local files and other streams.</summary>
public sealed partial class VideoDetailsSection : UserControl
{
    private string _watchUrl = string.Empty;

    public VideoDetailsSection() => InitializeComponent();

    public void Show(VideoDetails? details)
    {
        Visibility = details is null ? Visibility.Collapsed : Visibility.Visible;
        if (details is null)
            return;
        _watchUrl = details.WatchUrl;
        TitleText.Text = details.Title;
        SetOptional(ChannelText, ChannelText, details.Channel);
        SetOptional(FactsText, FactsText, string.Join("  ·  ", details.Facts.Select(f => $"{f.Label}: {f.Value}")));
        UrlText.Text = details.WatchUrl;
        CopyButton.Content = "Copy URL";
        SetOptional(DescriptionText, DescriptionScroll, details.Description);
    }

    private static void SetOptional(TextBlock block, FrameworkElement container, string? text)
    {
        block.Text = text ?? string.Empty;
        container.Visibility = string.IsNullOrEmpty(text) ? Visibility.Collapsed : Visibility.Visible;
    }

    private void OnCopyUrl(object sender, RoutedEventArgs e)
    {
        try
        {
            var data = new DataPackage();
            data.SetText(_watchUrl);
            Clipboard.SetContent(data);
            CopyButton.Content = "Copied";
        }
        catch { CopyButton.Content = "Couldn't copy"; } // another app holds the clipboard
    }

    private async void OnOpenInBrowser(object sender, RoutedEventArgs e)
    {
        try { await Windows.System.Launcher.LaunchUriAsync(new Uri(_watchUrl)); }
        catch { /* no default browser */ }
    }
}
