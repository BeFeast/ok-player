using Microsoft.UI.Xaml;
using OkPlayer.Core;

namespace OkPlayer.App.ViewModels;

/// <summary>The large card at the top of Home: the latest item and what its button does. The poster belongs to
/// <see cref="Item"/> and may arrive later.</summary>
public sealed class HomeLeadEntry(RecentEntry item, HomeLead lead)
{
    public RecentEntry Item { get; } = item; // no init accessors: the generated XAML type info can't compile them
    public HomeLead Lead { get; } = lead;
    public string Glyph => Lead.Action == HomeAction.ReturnToVideo ? "\uE72B" : "\uE768"; // Back : Play
    public string ButtonName => Lead.Button + ", " + Item.Title; // for screen readers
    public string MoreName => "More actions, " + Item.Title;
    public Visibility ProgressVisibility => Lead.ShowsProgress ? Visibility.Visible : Visibility.Collapsed;
    public Visibility StateVisibility => Lead.State.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
}
