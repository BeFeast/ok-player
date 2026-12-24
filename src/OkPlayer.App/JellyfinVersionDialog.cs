using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App;

/// <summary>Asks which edition of a title to play.</summary>
internal static class JellyfinVersionDialog
{
    /// <returns>Null when the viewer chose none.</returns>
    public static async Task<JellyfinVersion?> PickAsync(
        string title, IReadOnlyList<JellyfinVersion> versions, XamlRoot root, ElementTheme theme)
    {
        var list = new ListView { ItemsSource = versions, DisplayMemberPath = nameof(JellyfinVersion.Label), SelectedIndex = 0 };
        var dialog = new ContentDialog
        {
            Title = title, Content = list, PrimaryButtonText = "Play", CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary, XamlRoot = root, RequestedTheme = theme,
        };
        try
        {
            return await dialog.ShowAsync() == ContentDialogResult.Primary ? list.SelectedItem as JellyfinVersion : null;
        }
        catch (COMException)
        {
            return null; // another dialog is open
        }
    }
}
