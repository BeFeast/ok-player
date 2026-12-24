using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.App.ViewModels;

/// <summary>A video, or a heading, in the YouTube window.</summary>
public sealed partial class YouTubeRow : ObservableObject
{
    [ObservableProperty] private ImageSource? _picture;

    /// <summary>Null for a heading.</summary>
    public YouTubeCard? Card { get; private set; }

    public string Heading { get; private init; } = string.Empty;

    /// <summary>Marks can be changed.</summary>
    public bool Writable { get; private set; }

    public string Key => Card?.Id ?? "heading:" + Heading;

    public string Title => Card?.Title ?? string.Empty;
    public string Channel => Card?.Channel ?? string.Empty;
    public string Detail => Card is null ? string.Empty : YouTubeText.Detail(Card);
    public string Reason => Card?.Reason ?? string.Empty;
    public string Length => Card is null ? string.Empty : YouTubeText.Length(Card);
    public string Badge => Card is null ? string.Empty : YouTubeText.Badge(Card);
    public double Percent => Card?.Percent ?? 0;
    public bool Later => Card?.Later == true;
    public bool Viewed => Card?.Viewed == true;
    public bool Starred => Card?.Starred == true;

    public Visibility HeadingVisibility => Show(Card is null);
    public Visibility CardVisibility => Show(Card is not null);
    public Visibility ChannelVisibility => Show(Card is { ChannelId: not null, Channel: not null });
    public Visibility ReasonVisibility => Show(Reason.Length > 0);
    public Visibility LengthVisibility => Show(Length.Length > 0);
    public Visibility BadgeVisibility => Show(Badge.Length > 0);
    public Visibility PercentVisibility => Show(Percent > 0);

    public static YouTubeRow Of(string heading) => new() { Heading = heading };

    public static YouTubeRow Of(YouTubeCard card, bool writable) => new() { Card = card, Writable = writable };

    /// <summary>The same video with other marks.</summary>
    public void Update(YouTubeCard card, bool writable)
    {
        if (card.Thumbnail != Card?.Thumbnail)
            Picture = null;
        (Card, Writable) = (card, writable);
        OnPropertyChanged(string.Empty); // everything is computed from the card
    }

    /// <summary>What a screen reader says.</summary>
    public override string ToString() => Card is null ? Heading : YouTubeText.Spoken(Card);

    private static Visibility Show(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;
}

/// <summary>A heading, or a feed to open, at the side of the YouTube window.</summary>
public sealed partial class YouTubeSideRow : ObservableObject
{
    /// <summary>Null for a heading.</summary>
    public YouTubeFeedLink? Link { get; private set; }

    public string Title { get; private set; } = string.Empty;

    /// <summary>A pinned channel is also among all channels, so the section belongs to the key.</summary>
    public string Key => Link is null ? "heading:" + Title : KeyOf(Link);

    public string Count => Link is { Count: > 0 } link ? link.Count.ToString() : string.Empty;
    public string Glyph => Link switch
    {
        { Id: YouTubeBrowser.Home } => "\uE80F",
        { Id: YouTubeBrowser.Subscriptions } => "\uE8F1",
        { Id: "watch_later" } => "\uE823",
        { Id: "favorites" } => "\uE734",
        { Section: "groups" } => "\uE8B7",
        { Section: "topics" } => "\uE721",
        { Section: "feeds" } => "\uE714",
        _ => "\uE77B",
    };
    public Visibility HeadingVisibility => Link is null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility LinkVisibility => Link is null ? Visibility.Collapsed : Visibility.Visible;

    public static string KeyOf(YouTubeFeedLink link) => link.Section + "/" + link.Id;

    public static YouTubeSideRow Of(string heading) => new() { Title = heading };

    public static YouTubeSideRow Of(YouTubeFeedLink link) => new() { Link = link, Title = link.Title };

    public void Update(YouTubeFeedLink link)
    {
        if (link == Link)
            return;
        (Link, Title) = (link, link.Title);
        OnPropertyChanged(string.Empty);
    }

    /// <summary>What a screen reader says.</summary>
    public override string ToString() => Link is { Count: > 0 } link ? $"{Title}, {link.Count} not watched" : Title;
}
