using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>Where the media being opened is to start. It is held until that media is loaded and long enough to go
/// there, and is given out once. Not thread-safe: the shell uses it on its UI thread only.</summary>
public sealed class ResumePlace
{
    /// <summary>A place somebody named, such as a link or the command line. It is taken as it is and comes before
    /// <see cref="Remembered"/>.</summary>
    public double? Exact { get; set; }

    /// <summary>The place in History. It counts only outside the beginning and the end
    /// (<see cref="HomeLead.IsResumable"/>).</summary>
    public double? Remembered { get; set; }

    /// <summary>Whether to go to a place that History had for the open media only after it was opened.</summary>
    /// <param name="position">Where the media is now.</param>
    /// <param name="found">The viewer has just found the moved file this place belongs to, so it counts wherever it is
    /// further. Otherwise History was read late, and a viewer who is well into the media stays there.</param>
    public static bool GoesToLate(double place, double position, bool found) =>
        found ? place > position : position <= 30;

    /// <summary>Whether History has to keep such a place until the viewer has come that far, because the player does not
    /// go there: the next save would write the present place over it. A viewer who is well into the media when History
    /// is read never chose to start over.</summary>
    /// <param name="resume">Whether films go on where they were left (Settings, Playback). If not, every film starts over,
    /// and only a place the viewer has just found is kept.</param>
    public static bool StaysInHistory(double place, double position, bool found, bool resume) =>
        place > position && (found ? !resume : resume && !GoesToLate(place, position, found));

    /// <summary>The viewer cleared History or removed an entry. If that was the one of what is open, its place is gone
    /// too, and a film that is still loading starts at its beginning. A place somebody named stays.</summary>
    /// <param name="open">What is open, or null.</param>
    public void HistoryRemoved(HistoryService history, string? open)
    {
        if (open is not null && history.IsRemoved(open))
            Remembered = null;
    }

    /// <summary>The media goes away, and its place with it.</summary>
    public void Clear() => Exact = Remembered = null;

    /// <summary>The second the media is left at. One it has still to go to comes first; null when that is the place in
    /// History.</summary>
    /// <param name="video">What YouTube gave. A live broadcast has no place, and the one in a trailer is not that of its
    /// film.</param>
    public double? Left(bool loaded, double position, double duration, YouTubeVideo? video = null) =>
        video is { IsLive: true } ? 0
        : video is { IsSubstitute: true } ? null
        : Exact is > 0 ? Exact
        : Remembered is not null ? null
        : !loaded ? 0
        : duration > 0 ? Math.Clamp(position, 0, duration) // libmpv can report a little past the end
        : Math.Max(0, position);

    /// <summary>Where the next start takes up the YouTube video that is open. One that is still looked up or loading counts
    /// from where it is about to start.</summary>
    /// <param name="video">What YouTube gave, or null before its answer.</param>
    /// <param name="reachedEnd">It has played to its end, though the viewer may have gone back since.</param>
    /// <param name="inHistory">Its place in History.</param>
    /// <param name="openedBeforeHistory">It was opened while History could not be read, so <see cref="Remembered"/> may
    /// lack that place.</param>
    /// <returns>Null when nothing of the video itself is known.</returns>
    public double? ForNextStart(YouTubeVideo? video, bool loaded, double position, double duration, bool reachedEnd,
        double? inHistory, bool openedBeforeHistory)
    {
        if (video is { IsLive: true })
            return 0;
        if (video is { IsSubstitute: true })
            return inHistory; // what plays is another video
        if (reachedEnd && (!loaded || position >= duration - 1))
            return 0; // watched, as in History
        if ((Exact ?? Remembered) is { } start)
            return start;
        if (!loaded)
            return openedBeforeHistory ? inHistory ?? 0 : 0; // else it starts at its beginning
        return Left(loaded, position, duration);
    }

    /// <summary>The second to go to now, or null. Ask again whenever an argument changes.</summary>
    /// <param name="loaded">The media that was opened last is loaded. Before that, a duration can still be the one of
    /// the media it replaced (#1592).</param>
    /// <param name="duration">Seconds. A stream can report a smaller number first.</param>
    /// <param name="position">Seconds into it. A live stream starts anew each time and only ever grows: once it plays, a
    /// place beyond its length belongs to an earlier visit.</param>
    public double? Take(bool loaded, string path, double duration, double position = 0)
    {
        if (!loaded || !(duration > 0))
            return null;
        if (Exact is { } exact)
        {
            if (exact > duration)
            {
                if (position > 5)
                    Clear();
                return null; // a later, larger duration may cover it
            }
            Clear();
            return Math.Min(exact, Math.Max(0, duration - 0.5)); // not onto the end, which would count as watched
        }
        double? remembered = Remembered;
        Remembered = null;
        return remembered is { } place && HomeLead.IsResumable(path, place, duration) ? place : null;
    }
}
