using System;
using System.Collections.Generic;
using System.IO;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>Which queue a source belongs to: what was chosen in Music, or everything else.</summary>
public enum MediaLane { Video, Music }

/// <summary>A queue that waits while the other one plays: everything needed to go on with it.</summary>
/// <param name="path">What was open in it.</param>
/// <param name="queue">Null while the folder of the file was still being listed; it is listed again then.</param>
public sealed class ParkedLane(MediaLane lane, string path, Playlist? queue)
{
    internal ParkedLane? Withdraw(IReadOnlySet<string> gone, Func<string, string> titleOf, Func<string, bool> isPrivate)
    {
        bool there = !gone.Contains(Source);
        Queue?.Withdraw(gone);
        if (there)
            return this;
        return Queue is { Current: { } next } remaining
            ? new ParkedLane(Lane, next, remaining)
            {
                Paused = Paused,
                AwaitingPlay = AwaitingPlay,
                Repeat = Repeat,
                Shuffle = Shuffle,
                Title = ParkedLane.DisplayTitle(titleOf(next)),
                Withheld = Withheld,
                Guest = Guest,
                Private = Guest || isPrivate(next), // as the next entry of a queue is
            }
            : null;
    }

    public MediaLane Lane => lane;

    public Playlist? Queue => queue;

    /// <summary>The queue, or one of the file alone when its folder was not listed: something is about to be added to
    /// it.</summary>
    internal Playlist MakeQueue() =>
        queue ??= new Playlist(new[] { path }, path, sort: false) { Repeat = Repeat, Shuffle = Shuffle };

    /// <summary>What to open. The queue knows better: a Jellyfin title gets a new location there.</summary>
    public string Source => queue?.Current ?? path;

    /// <summary>Seconds into it. Null when it had still to go to its place in History.</summary>
    public double? Position { get => _position; init => _position = value; }

    private double? _position;

    /// <summary>What it holds was watched on elsewhere.</summary>
    internal void MoveTo(double position) => _position = position;

    public bool Paused { get; init; }

    /// <summary>It came back from the last start and has not played since.</summary>
    public bool AwaitingPlay { get; init; }

    /// <summary>It came back from the last start and could not open yet: nothing of it was played.</summary>
    public bool NotOpened { get; init; }

    /// <summary>It has played to its end, and more of the queue follows.</summary>
    public bool Ended { get; init; }

    public RepeatMode Repeat { get; init; }

    public bool Shuffle { get; init; }

    /// <summary>The tracks the viewer has chosen in it by hand, for its next entries.</summary>
    public HandTracks? ByHand { get => _byHand; init => _byHand = value; }

    private HandTracks? _byHand;

    public string Title { get; init; } = string.Empty;

    /// <summary>The next start must not bring it back, also when it is in front again by then.</summary>
    public bool Withheld { get; set; }

    /// <summary>It is a queue of a private session: see <see cref="QueueResume.Guest"/>.</summary>
    public bool Guest { get; set; }

    /// <summary>What is parked was open in a private session itself: see
    /// <see cref="OkPlayer.App.Services.HistoryService.IsFromPrivate"/> when it was parked. It is so again when it comes back,
    /// also when an ordinary queue has come to the same file since. Unlike <see cref="Guest"/>, not what only waited here
    /// during the session.</summary>
    public bool Private { get; init; }

    /// <summary>An ordinary queue had come to it by itself, and it had not loaded yet: see
    /// <see cref="OkPlayer.App.Services.HistoryService.IsReached"/> when it was parked.</summary>
    public bool Reached { get; init; }

    /// <summary>It is still on its way there when it comes back. After a private session that began meanwhile it is not: see
    /// <see cref="Guest"/>.</summary>
    public bool Arrives => Reached && !Guest;

    /// <summary>What <see cref="Private"/> says when it comes back.</summary>
    public bool ReturnsPrivate => Private && !Arrives;

    /// <summary>What the viewer has changed for the film, or null when it had not loaded.</summary>
    public FilmLook? Look { get => _look; init => _look = value; }

    private FilmLook? _look;

    /// <summary>The film it holds was watched on elsewhere, and was left like this.</summary>
    internal void LooksLike(FilmLeft left) => (_look, _byHand) = (left.Look, left.ByHand);

    /// <summary>The same, with the film left like this.</summary>
    internal ParkedLane LeftLike(FilmLeft left)
    {
        ParkedLane same = With(queue, Position);
        same.LooksLike(left);
        return same;
    }

    /// <summary>The same with a queue of its own, which changes to this one do not reach.</summary>
    internal ParkedLane Copy(double? position)
    {
        Playlist? copy = null;
        if (queue is not null)
        {
            copy = Playlist.Restore([.. queue.Items], queue.CurrentIndex, [.. queue.ShuffledOrder], queue.Repeat);
            copy.Origin = queue.Origin;
        }
        return With(copy, position);
    }

    /// <summary>The same with another queue, which has its own play modes.</summary>
    internal ParkedLane With(Playlist queue) => With(queue, Position, queue.Repeat, queue.Shuffle);

    private ParkedLane With(Playlist? other, double? position, RepeatMode? repeat = null, bool? shuffle = null) =>
        new(lane, Source, other)
        {
            Position = position,
            Paused = Paused,
            AwaitingPlay = AwaitingPlay,
            NotOpened = NotOpened,
            Ended = Ended,
            Repeat = repeat ?? Repeat,
            Shuffle = shuffle ?? Shuffle,
            ByHand = ByHand,
            Title = Title,
            Withheld = Withheld,
            Guest = Guest,
            Private = Private,
            Reached = Reached,
            Look = Look,
        };

    /// <summary>"Interstellar.mp4" is "Interstellar": the way back names the film, not its file.</summary>
    public static string DisplayTitle(string title)
    {
        title = title.Trim();
        return MediaFormats.IsMedia(title) ? Path.GetFileNameWithoutExtension(title) : title;
    }
}

/// <summary>
/// The two queues of the player, Video and Music. One is in front, the other can wait. The rules are the shared core's
/// (<c>okp_core::media_lanes</c>); <c>tests/fixtures/media_lanes.json</c> holds both to the same cases. What is in front
/// stays with the shell, which hands it in when it changes: null when nothing is loaded, or when it has played to its
/// end. Not thread-safe.
/// </summary>
public sealed class MediaLanes
{
    /// <summary>The lane in front, or the last one that was.</summary>
    public MediaLane Active { get; private set; }

    /// <summary>What waits, always of the other lane.</summary>
    public ParkedLane? Parked { get; private set; }

    /// <summary>Something is opened. Returns whether it begins another lane, so that the queue in front is not its
    /// queue.</summary>
    /// <param name="chosen">The lane it was chosen in. Null for an open from elsewhere, such as a file, a link or
    /// History: that belongs to Video, unless it is a step within the queue in front.</param>
    /// <param name="inQueue">The queue in front has it.</param>
    public bool Open(MediaLane? chosen, bool inQueue, ParkedLane? front)
    {
        if (chosen is null && inQueue)
            return false;
        MediaLane lane = chosen ?? MediaLane.Video;
        if (lane == Active)
            return false;
        Parked = front; // what waited was of this lane, and is replaced
        Active = lane;
        return true;
    }

    /// <summary>What waits comes to the front, and <paramref name="front"/> waits in its place.</summary>
    public ParkedLane? Return(ParkedLane? front)
    {
        if (Parked is not { } back)
            return null;
        Parked = front;
        Active = back.Lane;
        return back;
    }

    /// <summary>What waits is as it was before the private session again.</summary>
    public void PutBack(ParkedLane parked) => Parked = parked;

    /// <summary>The private session began, or History was cleared: see <see cref="QueueResume"/>, which does the
    /// same for the queue in front.</summary>
    /// <param name="privateSession">The former.</param>
    public void Withhold(bool privateSession = false)
    {
        if (Parked is not { } parked)
            return;
        parked.Withheld = true;
        parked.Guest |= privateSession;
    }

    /// <summary>A guest lane must not be offered alongside a returning public queue.</summary>
    public void DropGuest()
    {
        if (Parked is { Private: true })
            Parked = null;
    }

    /// <summary>The viewer removed files from History.</summary>
    public void HistoryRemoved(IReadOnlyCollection<string> paths)
    {
        if (Parked is { } parked)
            parked.Withheld |= QueueResume.MayHold(parked.Queue, paths);
    }

    /// <summary>A file is gone. What waits goes with it when it would come back to that file, and only loses the entry
    /// otherwise.</summary>
    /// <returns>Whether nothing waits any more.</returns>
    public bool RemoveMedia(string path)
    {
        if (Parked is not { } parked)
            return false;
        if (HomeLead.IsSameMedia(path, parked.Source))
        {
            Parked = null;
            return true;
        }
        parked.Queue?.RemoveMedia(path);
        return false;
    }

    /// <summary>The server does not give these any more. What waits loses them, and when it stood at one of them, it waits at the
    /// next entry instead. It is gone only when nothing is left of it.</summary>
    /// <param name="titleOf">What the way back calls an entry.</param>
    /// <param name="isPrivate">Whether it was open in a private session itself.</param>
    /// <returns>Whether it waits elsewhere now, or not at all.</returns>
    public bool Withdraw(IReadOnlySet<string> gone, Func<string, string> titleOf, Func<string, bool> isPrivate)
    {
        if (Parked is not { } parked)
            return false;
        Parked = parked.Withdraw(gone, titleOf, isPrivate);
        return Parked != parked;
    }

    /// <summary>What the way back is called, as on Linux.</summary>
    public static string ReturnLabel(MediaLane lane) =>
        lane == MediaLane.Music ? "Return to Now Playing" : "Return to video";

    /// <summary>The same, with more room.</summary>
    public static string ReturnHint(MediaLane lane) =>
        lane == MediaLane.Music ? "Return to Now Playing" : "Return to the video where it stopped";
}
