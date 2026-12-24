using System;
using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Xaml.Media;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.ViewModels;

/// <summary>A film or an episode started on the Jellyfin server, on Home.</summary>
public sealed partial class JellyfinCard : ObservableObject
{
    internal const double Width = 110; // as in the template

    internal JellyfinCard(JellyfinVideo film)
    {
        (Film, Id, Title) = (film, film.Id, film.Title);
        Show(film);
    }

    /// <summary>What a click opens.</summary>
    internal JellyfinVideo Film { get; private set; }

    public string Id { get; }

    public string Title { get; }

    [ObservableProperty] private string _detail = string.Empty;
    [ObservableProperty] private string _name = string.Empty; // for screen readers
    [ObservableProperty] private double _progressWidth;
    [ObservableProperty] private ImageSource? _poster;

    /// <summary>The same film again, maybe at another place.</summary>
    internal void Show(JellyfinVideo film)
    {
        Film = film;
        Detail = JellyfinText.Detail(new JellyfinEntry(film.Id, film.Title, film.Kind, Video: film));
        Name = Detail.Length > 0 ? $"{Title}, {Detail}" : Title;
        ProgressWidth = double.IsFinite(film.Progress) ? Math.Clamp(film.Progress, 0, 1) * Width : 0;
    }
}
