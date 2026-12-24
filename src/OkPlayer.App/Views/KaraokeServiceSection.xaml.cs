using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>The karaoke service in Settings. The core checks, keeps and tests what is typed here; a saved token never
/// comes back from it.</summary>
public sealed partial class KaraokeServiceSection : UserControl
{
    private string _shownUrl = string.Empty; // another text in the box is an edit the viewer has not saved

    public KaraokeServiceSection()
    {
        InitializeComponent();
        Loaded += (_, _) =>
        {
            App.Karaoke.Changed -= Render;
            App.Karaoke.Changed += Render;
            Render();
        };
        Unloaded += (_, _) => App.Karaoke.Changed -= Render;
    }

    private void Render()
    {
        KaraokeService service = App.Karaoke.Service;
        string url = service.ServiceUrl ?? string.Empty;
        if (UrlBox.Text == _shownUrl)
            UrlBox.Text = url;
        _shownUrl = url;
        TokenBox.PlaceholderText = service.HasToken ? $"Saved {service.TokenHint} (type to replace)" : "Optional on a trusted network";
        RemoveTokenButton.IsEnabled = service.HasToken;
        TestButton.IsEnabled = service.CanTest;
        ServiceText.Text = service.Detail is { Length: > 0 } detail ? $"{service.Message}. {detail}" : service.Message;
    }

    private async void OnSave(object sender, RoutedEventArgs e) => await SaveAsync();

    private async void OnRemoveToken(object sender, RoutedEventArgs e) => await SaveAsync(removeToken: true);

    private async void OnTest(object sender, RoutedEventArgs e)
    {
        if (await SaveAsync()) // what is tested is what is typed
            await App.Karaoke.TestServiceAsync();
    }

    private async Task<bool> SaveAsync(bool removeToken = false)
    {
        string typed = UrlBox.Text;
        if (await App.Karaoke.SaveServiceAsync(typed, TokenBox.Password, removeToken) is { } refusal)
        {
            ServiceText.Text = refusal;
            return false;
        }
        TokenBox.Password = string.Empty;
        if (UrlBox.Text == typed)
            UrlBox.Text = _shownUrl; // as the core writes it
        Render();
        return true;
    }

    private async void OnClear(object sender, RoutedEventArgs e)
    {
        ClearButton.IsEnabled = false;
        CacheText.Text = await App.Karaoke.ClearCacheAsync();
        ClearButton.IsEnabled = true;
    }
}
