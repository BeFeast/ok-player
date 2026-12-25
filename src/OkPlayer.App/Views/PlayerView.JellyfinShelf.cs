using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Linq;
using Microsoft.UI.Xaml;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.App.Views;

/// <summary>The films started on the Jellyfin server, on Home under the local ones. What is there and when is up to
/// <see cref="JellyfinShelf"/>.</summary>
public sealed partial class PlayerView
{
    private JellyfinShelf? _jellyfinShelf;
    private JellyfinPosters? _jellyfinCardPosters;
    private bool _homeOpen; // the shelf knows that Home is in front

    public ObservableCollection<JellyfinCard> JellyfinCards { get; } = new();

    /// <summary>The local cards were listed.</summary>
    private void ShowJellyfinShelf()
    {
        if (_viewUnloaded)
            return;
        if (_jellyfinShelf is null)
        {
            _jellyfinShelf = new JellyfinShelf(Jellyfin, () => NewJellyfinSessionFile().Exists, () => _history.Private);
            _jellyfinShelf.Changed += RenderJellyfinShelf;
            _jellyfinCardPosters = new JellyfinPosters(Jellyfin);
            _jellyfinCardPosters.Loaded += OnJellyfinCardPoster;
        }
        List<LocalFilm> locals = Recents
            .Select(card => new LocalFilm(card.Path, card.Title, _history.Get(card.Path)?.Duration ?? 0)).ToList();
        if (CurrentPage == PlayerPage.Home && !_homeOpen)
        {
            _homeOpen = true;
            _jellyfinCardPosters?.Retry();
            _jellyfinShelf.Open(locals);
        }
        else
        {
            _jellyfinShelf.LocalsChanged(locals);
        }
        RenderJellyfinShelf();
    }

    private void LeaveJellyfinShelf()
    {
        _homeOpen = false;
        _jellyfinShelf?.Close();
    }

    /// <summary>As many cards as fit, like those of "Recent". The rest is in the Jellyfin window.</summary>
    private void RenderJellyfinShelf()
    {
        if (_viewUnloaded || _jellyfinShelf is not { } shelf)
            return;
        // Two welcome layouts: the page with rows when there is something for one, else the centred first-run hero.
        bool rows = Recents.Count > 0 || shelf.Shown;
        WelcomeVariationA.Visibility = VisIf(rows);
        WelcomeFirstRun.Visibility = VisIf(!rows);

        JellyfinShelfPanel.Visibility = VisIf(shelf.Shown);
        JellyfinShelfMessage.Text = shelf.Message ?? string.Empty;
        int fit = RecentsShelf.VisibleCount(HomeRowWidth, shelf.Films.Count, JellyfinCard.Width, RecentCardSpacing);
        ListSync.Apply(JellyfinCards, shelf.Films.Take(fit).ToList(), card => card.Id, film => film.Id,
            film => new JellyfinCard(film), (card, film) => card.Show(film));
        if (!shelf.Shown)
            return;
        foreach (JellyfinCard card in JellyfinCards.Where(card => card.Poster is null && card.Film.Artwork).ToList())
            if (_jellyfinCardPosters?.Get(card.Id) is { } image)
                OnJellyfinCardPoster(card.Id, image);
    }

    private async void OnJellyfinCardPoster(string id, byte[] image)
    {
        if (JellyfinCards.FirstOrDefault(card => card.Id == id) is { Poster: null } shown
            && await PosterImage.DecodeAsync(image, 2 * (int)JellyfinCard.Width) is { } poster)
            shown.Poster = poster;
    }

    /// <summary>Play it where it was left. The film that is loaded is shown where it is, the one that is parked comes back
    /// with its queue, and one that waits in front is asked for again.</summary>
    private void OnJellyfinCardClick(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: string id } || JellyfinCards.FirstOrDefault(card => card.Id == id) is not { } card)
            return;
        switch (_queueReturn.ClickOn(card.Film, _lanes.Parked))
        {
            case JellyfinCardClick.Show:
                Choose(); // a playlist that is still being read does not replace it
                // Also when an earlier click has not got its new location.
                if (_currentPath is { } open && (ChosenAgain(open) || _jellyfin?.NeedsNewLocation(open) == true))
                    _ = KeepPlaceFromNowAsync(open, card.Film);
                ReturnToVideo();
                break;
            case JellyfinCardClick.Retry:
                if (_queueReturn.Front is { } waiting)
                    ChosenWaiting(waiting.Row);
                RetryWaiting();
                break;
            case JellyfinCardClick.BringBack:
                _ = ReturnToParkedAsync(chosen: true, card.Film);
                break;
            default:
                _ = OpenJellyfinFilmAsync(card.Film);
                break;
        }
    }

    /// <summary>The film that is open was of a private session that is over, and the viewer has chosen it since. One that was
    /// open in the session itself needs a new location for that: it is loaded once more, at the place it has.</summary>
    private async Task KeepPlaceFromNowAsync(string stream, JellyfinVideo film)
    {
        if (_jellyfin is not { } jellyfin)
            return;
        if (_jellyfinQueue.Find(stream) is not { } title || !jellyfin.KeepFromNow(title))
            return;
        int choice = _opens.Choice, open = _openGeneration;
        var (playback, problem) = await _jellyfinQueue.ReopenAsync(stream, () => _playlist, film);
        if (_viewUnloaded || choice != _opens.Choice || open != _openGeneration)
            return; // something else was opened meanwhile
        if (playback is null)
        {
            if (problem is not null)
                ShowToast("Your place in this film is not kept. Open it again from the Jellyfin window.");
            return;
        }
        bool paused = Vm.IsPaused;
        double? place = ((IQueueReturnPlayer)this).Place;
        FilmLook? look = Vm.HasMedia ? Vm.Look(_addedSubtitles.Files) : null;
        _opens.OpenAgain(() => PlayJellyfin(playback));
        if (_currentPath != playback.Stream)
            return; // it did not open, and the viewer has been told
        if (look is not null)
        {
            Vm.Restore(look);
            _addedSubtitles.Again(look.SubtitleFiles);
            _lookAgain = look;
        }
        if (place is > 0)
            _resume.Exact = place;
        if (paused)
            Vm.Pause();
    }

    private void CloseJellyfinShelf()
    {
        _jellyfinShelf?.Dispose();
        _jellyfinCardPosters?.Dispose();
    }
}
