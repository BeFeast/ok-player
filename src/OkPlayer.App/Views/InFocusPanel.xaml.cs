using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OkPlayer.App.Services;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;
using OkPlayer.Core.Jellyfin;
using Windows.Storage.Streams;

namespace OkPlayer.App.Views;

/// <summary>Draws an <see cref="InFocusSession"/> over the video. Each part is rebuilt only when what it shows has
/// changed, so playback does not disturb the scroll position or a row under the pointer.</summary>
public sealed partial class InFocusPanel : UserControl
{
    private readonly Dictionary<int, Border> _portraitHosts = [];
    private readonly Dictionary<int, ImageSource> _portraits = [];
    private InFocusSession? _session;
    private object? _chapterShown, _sceneShown, _bodyShown, _pageShown;

    public event Action? CloseRequested;
    public event Action<double>? SeekRequested;
    public event Action<ExternalLink>? LinkRequested;
    public event Action<JellyfinVideo>? FilmRequested;

    public InFocusPanel() => InitializeComponent();

    public void Attach(InFocusSession session)
    {
        Detach();
        _session = session;
        session.Changed += Render;
        session.PortraitLoaded += OnPortraitLoaded;
        Render();
    }

    public void Detach()
    {
        if (_session is not { } session)
            return;
        session.Changed -= Render;
        session.PortraitLoaded -= OnPortraitLoaded;
        _session = null;
    }

    private void OnBack(object sender, RoutedEventArgs e) => _session?.ShowCast();

    private void OnClose(object sender, RoutedEventArgs e) => CloseRequested?.Invoke();

    private void Render()
    {
        if (_session is not { } s)
            return;
        FilmActor? actor = s.Actor is { } index ? s.Film?.Cast[index] : null;
        BackButton.Visibility = VisibleIf(actor is not null);
        CaptionText.Text = actor is null ? "In Focus" : actor.Role ?? "Cast";
        TitleText.Text = actor?.Name ?? s.Film?.Title ?? "";
        TitleText.Visibility = VisibleIf(TitleText.Text.Length > 0);
        ChapterHost.Visibility = SceneHost.Visibility = PageHost.Visibility = VisibleIf(actor is null);

        if (Differs(ref _chapterShown, s.Chapter ?? (object)"none"))
            Fill(ChapterHost, s.Chapter is { } chapter ? [ChapterRow(chapter)] : []);
        if (Differs(ref _sceneShown, s.Scene ?? (object)"none"))
            Fill(SceneHost, s.Scene is { } scene ? [SceneCard(scene)] : []);
        if (Differs(ref _pageShown, s.Page ?? (object)"none"))
            Fill(PageHost, s.Page is { } page ? Page(page) : []);
        if (Differs(ref _bodyShown, (s.State, s.Notice, s.Film, s.Actor, s.OtherFilms, s.OtherFilmsFailed, s.People, s.OnScreen)))
        {
            _portraitHosts.Clear();
            if (s.Portraits.Count == 0)
                _portraits.Clear(); // another film
            Fill(BodyHost, Body(s));
        }
    }

    private static bool Differs(ref object? shown, object next)
    {
        if (Equals(shown, next))
            return false;
        shown = next;
        return true;
    }

    private IEnumerable<UIElement> Body(InFocusSession s)
    {
        if (s.State == InFocusState.Loading)
            return [Busy("Loading credits\u2026")];
        if (s.State != InFocusState.Ready || s.Film is not { } film)
        {
            var notice = new List<UIElement> { Text(s.Notice ?? "", "PrimaryText", new Thickness(8)) };
            if (s.State == InFocusState.Failed)
                notice.Add(RetryButton());
            return notice;
        }
        return s.Actor is null ? Cast(s, film) : OtherFilms(s);
    }

    private IEnumerable<UIElement> Cast(InFocusSession s, FilmDetails film)
    {
        if (s.OnScreen.Count > 0)
        {
            yield return Heading("In this scene");
            foreach (int index in s.OnScreen)
                yield return ActorRow(s, film, index);
        }
        else if (s.People == JellyfinPeopleState.Preparing)
            yield return Busy("Finding who is in each scene\u2026");
        else if (s.People == JellyfinPeopleState.Offline)
            yield return Text("Connect to the internet once to see who is in each scene.", "SecondaryText", new Thickness(8));

        yield return Heading(s.OnScreen.Count > 0 ? "Also in this film" : "Film cast");
        if (film.Cast.Count == 0)
            yield return Text("No cast credits for this title.", "PrimaryText", new Thickness(8));
        for (int index = 0; index < film.Cast.Count; index++)
            if (!s.OnScreen.Contains(index))
                yield return ActorRow(s, film, index);
    }

    private IEnumerable<UIElement> OtherFilms(InFocusSession s)
    {
        yield return Heading("Also in your library");
        if (s.OtherFilmsFailed)
        {
            yield return Text("Couldn\u2019t check your library.", "PrimaryText", new Thickness(8));
            yield return RetryButton();
        }
        else if (s.OtherFilms is not { } films)
            yield return Busy("Checking your library\u2026");
        else if (films.Count == 0)
            yield return Text("No other movies found.", "PrimaryText", new Thickness(8));
        else
            foreach (var film in films)
                yield return FilmRow(film.Title, film.Year);
    }

    private IEnumerable<UIElement> Page(FilmPage page)
    {
        if (page.Overview is not null || page.Facts.Length > 0)
        {
            yield return Heading("About this film");
            if (page.Facts.Length > 0)
                yield return Text(page.Facts, "SecondaryText", new Thickness(8, 2, 8, 4));
            if (page.Overview is { } overview)
                yield return Text(overview, "PrimaryText", new Thickness(8, 2, 8, 4));
        }
        if (page.Trailers.Count > 0)
        {
            yield return Heading(page.Trailers.Count == 1 ? "Trailer" : "Trailers");
            foreach (var trailer in page.Trailers)
                yield return LinkRow(trailer, "\uE768");
        }
        if (page.Links.Count > 0)
        {
            yield return Heading("On the web");
            foreach (var link in page.Links)
                yield return LinkRow(link, "\uE774");
        }
        if (page.Similar.Count > 0)
        {
            yield return Heading("Similar films in your library");
            foreach (var film in page.Similar)
                yield return film.Video is { } video ? PlayRow(film, video) : FilmRow(film.Title, film.Year);
        }
    }

    // ---- rows ----

    private Button ChapterRow(FilmChapter chapter)
    {
        string time = InFocusTime.Format(chapter.StartSeconds);
        var label = Text($"Current chapter \u00B7 {time}", "SecondaryText", default);
        var row = Row(new FontIcon { Glyph = "\uE72C", FontSize = 14, Foreground = Accent },
            [label, Text(chapter.Name, "PrimaryText", default)], $"Restart {chapter.Name} at {time}");
        row.Background = Tile;
        row.Margin = new Thickness(0, 0, 0, 6);
        row.Click += (_, _) => SeekRequested?.Invoke(chapter.StartSeconds);
        return row;
    }

    private Border SceneCard(SceneNotes scene)
    {
        var lines = new StackPanel { Spacing = 4 };
        if (scene.Visible.Count > 0)
            lines.Children.Add(Text("On screen", "SecondaryText", default));
        foreach (string who in scene.Visible)
            lines.Children.Add(Text(who, "PrimaryText", default));
        if (scene.Music is { } music)
        {
            var text = Text($"\u266A {music}", "PrimaryText", default);
            text.Foreground = Accent;
            lines.Children.Add(text);
        }
        if (scene.Fact is { } fact)
            lines.Children.Add(Text(fact, "PrimaryText", default));
        if (scene.Fact is not null && scene.Source is { } source)
            lines.Children.Add(Text(source, "SecondaryText", default));
        return new Border
        {
            Background = Tile, CornerRadius = new CornerRadius(10), Padding = new Thickness(10),
            Margin = new Thickness(0, 0, 0, 6), Child = lines,
        };
    }

    private Button ActorRow(InFocusSession s, FilmDetails film, int index)
    {
        FilmActor person = film.Cast[index];
        var host = new Border { Width = 34, Height = 34, CornerRadius = new CornerRadius(17), Background = Tile };
        _portraitHosts[index] = host;
        if (_portraits.TryGetValue(index, out var image))
            host.Background = Picture(image);
        else
        {
            var initials = Text(string.Concat(person.Name.Split(' ', StringSplitOptions.RemoveEmptyEntries).Take(2)
                .Select(word => System.Globalization.StringInfo.GetNextTextElement(word))), "SecondaryText", default);
            initials.Foreground = Accent;
            (initials.HorizontalAlignment, initials.VerticalAlignment) = (HorizontalAlignment.Center, VerticalAlignment.Center);
            host.Child = initials;
            if (s.Portraits.TryGetValue(index, out var jpeg))
                ShowPortrait(index, jpeg);
        }
        var text = new List<UIElement> { Text(person.Name, "PrimaryText", default) };
        if (person.Role is { } role)
            text.Add(Text(role, "SecondaryText", default));
        string name = person.Role is null ? person.Name : $"{person.Name}, {person.Role}";
        var row = Row(host, text, s.CanSelectActor ? $"{name}. Other films in your library" : name);
        if (s.CanSelectActor)
            row.Click += (_, _) => _session?.SelectActor(index);
        else
            row.IsHitTestVisible = row.IsTabStop = false; // disabled would grey the text out
        return row;
    }

    private Button LinkRow(ExternalLink link, string glyph)
    {
        var row = Row(new FontIcon { Glyph = glyph, FontSize = 14, Foreground = Accent },
            [Text(link.Name, "PrimaryText", default), Text(link.Address.Host, "SecondaryText", default)],
            $"Open {link.Name} in the browser");
        row.Click += (_, _) => LinkRequested?.Invoke(link);
        return row;
    }

    private Button PlayRow(SimilarFilm film, JellyfinVideo video)
    {
        var lines = new List<UIElement> { Text(film.Title, "PrimaryText", default) };
        if (film.Year is { } year)
            lines.Add(Text($"{year}", "SecondaryText", default));
        var row = Row(new FontIcon { Glyph = "\uE768", FontSize = 14, Foreground = Accent }, lines, $"Play {film.Title}");
        row.Click += (_, _) => FilmRequested?.Invoke(video);
        return row;
    }

    private TextBlock FilmRow(string title, long? year) =>
        Text(year is null ? title : $"{title} \u00B7 {year}", "PrimaryText", new Thickness(8, 6, 8, 6));

    private Button Row(UIElement icon, IEnumerable<UIElement> lines, string description)
    {
        var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        Fill(text, lines);
        var content = new Grid { ColumnSpacing = 9 };
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        content.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        content.Children.Add(icon);
        content.Children.Add(text);
        Grid.SetColumn(text, 1);
        var row = new Button { Style = (Style)Resources["RowButton"], Content = content };
        AutomationProperties.SetName(row, description);
        ToolTipService.SetToolTip(row, description);
        return row;
    }

    private Button RetryButton()
    {
        var button = new Button
        {
            Content = "Try again", Margin = new Thickness(8, 2, 8, 8), CornerRadius = new CornerRadius(7),
            AllowFocusOnInteraction = false,
        };
        button.Click += (_, _) => _session?.Retry();
        return button;
    }

    private StackPanel Busy(string text) => new()
    {
        Orientation = Orientation.Horizontal, Spacing = 9, Margin = new Thickness(8, 10, 8, 10),
        Children = { new ProgressRing { IsActive = true, Width = 16, Height = 16 }, Text(text, "SecondaryText", default) },
    };

    private TextBlock Heading(string text)
    {
        var heading = new TextBlock { Text = text, Style = (Style)Resources["HeadingText"] };
        AutomationProperties.SetHeadingLevel(heading, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level2);
        return heading;
    }

    private TextBlock Text(string text, string style, Thickness margin) =>
        new() { Text = text, Style = (Style)Resources[style], Margin = margin };

    private static void Fill(Panel host, IEnumerable<UIElement> children)
    {
        host.Children.Clear();
        foreach (var child in children)
            host.Children.Add(child);
    }

    private static Brush Accent => (Brush)Application.Current.Resources["OkOverVideoAccentBrush"];

    private static Brush Tile => (Brush)Application.Current.Resources["OkOverVideoHairlineBrush"];

    private static Visibility VisibleIf(bool value) => value ? Visibility.Visible : Visibility.Collapsed;

    // ---- portraits ----

    private void OnPortraitLoaded(int index)
    {
        if (_session?.Portraits.TryGetValue(index, out var jpeg) == true)
            ShowPortrait(index, jpeg);
    }

    private async void ShowPortrait(int index, byte[] jpeg)
    {
        InFocusSession? session = _session;
        FilmDetails? film = session?.Film;
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            await stream.WriteAsync(jpeg.AsBuffer());
            stream.Seek(0);
            var image = new BitmapImage { DecodePixelWidth = 102 };
            await image.SetSourceAsync(stream);
            if (session is null || _session != session || session.Film != film)
                return; // closed, or another film
            _portraits[index] = image;
            if (_portraitHosts.TryGetValue(index, out var host))
                (host.Background, host.Child) = (Picture(image), null);
        }
        catch (Exception e)
        {
            Log.Warn($"in focus: a portrait was not shown ({e.GetType().Name})"); // the initials stay
        }
    }

    private static ImageBrush Picture(ImageSource image) => new() { ImageSource = image, Stretch = Stretch.UniformToFill };
}
