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
    private string? _refusal; // why the last address was not saved, until the viewer goes on
    private string _refusedUrl = string.Empty;

    public KaraokeServiceSection()
    {
        InitializeComponent();
        Loaded += (_, _) =>
        {
            App.Karaoke.Changed -= Render;
            App.Karaoke.Changed += Render;
            Render();
        };
        Unloaded += (_, _) => Close();
        UrlBox.TextChanged += (_, _) =>
        {
            if (_refusal is null || UrlBox.Text == _refusedUrl)
                return;
            _refusal = null;
            Render();
        };
    }

    /// <summary>The window closes, which may come without <see cref="FrameworkElement.Unloaded"/>.</summary>
    public void Close() => App.Karaoke.Changed -= Render;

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
        ServiceText.Text = _refusal ?? (service.Detail is { Length: > 0 } detail ? $"{service.Message}. {detail}" : service.Message);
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
        (_refusal, _refusedUrl) = (null, typed);
        if (await App.Karaoke.SaveServiceAsync(typed, TokenBox.Password, removeToken) is { } refusal)
        {
            _refusal = refusal;
            Render(); // and whatever karaoke does meanwhile, the reason stays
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
