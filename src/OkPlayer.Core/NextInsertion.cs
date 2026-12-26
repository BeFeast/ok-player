using System.Collections.Generic;
using System.Linq;

namespace OkPlayer.Core;

public enum NextInsertionOutcome
{
    Queued,
    /// <summary>It is what plays, or what waits.</summary>
    Current,
    /// <summary>It is still to come in the queue, and stays where it is.</summary>
    Listed,
    /// <summary>There is no queue of its kind.</summary>
    NoQueue,
    /// <summary>A private session began or ended before it was known whether the file is there.</summary>
    Switched,
}

/// <summary>"Play Next" on Home and in History, and "Add to Up Next" in the YouTube window. As for songs in the music library
/// (<see cref="Music.MusicInsertion"/>), nothing starts, stops or comes to the front by it: a song goes into the music,
/// anything else into the video, also when that waits behind the other. Something opened from here is of the video lane
/// whatever it is, so a song also goes after a song that plays there.</summary>
/// <param name="Waits">The queue is the one that waits.</param>
/// <param name="Message">What to tell the user.</param>
public sealed record NextInsertion(NextInsertionOutcome Outcome, bool Waits, string Message)
{
    /// <param name="front">The queue in front, or null when nothing is open.</param>
    /// <param name="playing">What is open. The list of its folder lacks it when its extension is not a known one; it is
    /// put there with the insertion.</param>
    /// <param name="mode">Right after what plays, or at the end.</param>
    /// <param name="switched">The private session was switched since the viewer chose it. What was chosen in one stays out of a
    /// queue that is kept, and nobody has asked for the other way round.</param>
    public static NextInsertion Insert(MediaLanes lanes, Playlist? front, string? playing, string path, string title,
        QueueInsertMode mode = QueueInsertMode.PlayNext, bool switched = false)
    {
        if (switched)
            return new(NextInsertionOutcome.Switched, false,
                $"\u201C{title}\u201D was not added, because the private session was switched meanwhile. Choose it once more.");
        string? inFront = front is null ? null : front.Current ?? playing;
        bool song = MediaFormats.IsAudio(path);
        bool waits = !Takes(lanes.Active, inFront);
        Playlist? queue = !waits ? front : lanes.Parked is { } parked && Takes(parked.Lane, parked.Source) ? parked.MakeQueue() : null;
        if (queue is null || (waits ? lanes.Parked!.Source : inFront) is not { } current)
            return new(NextInsertionOutcome.NoQueue, false, song
                ? "No music is playing. Play something first, then choose what comes next."
                : "No video is playing. Play something first, then choose what comes next.");

        string what = $"\u201C{title}\u201D";
        bool append = mode == QueueInsertMode.Append;
        bool listed = append && !HomeLead.IsSameMedia(path, current) && queue.Items.Contains(path, MediaPathComparer.Instance);
        if (listed && !queue.PlayAgainAtEnd(path))
            return new(NextInsertionOutcome.Listed, waits, $"{what} is in Up Next already.");
        if (!listed && queue.QueueInsert(current, new List<string> { path }, mode) is null)
            return new(NextInsertionOutcome.Current, waits, waits ? $"{what} is waiting already." : $"{what} is playing already.");
        if (append)
            return new(NextInsertionOutcome.Queued, waits, !waits ? $"{what} was added to Up Next."
                : lanes.Parked!.Lane == MediaLane.Music ? $"{what} was added to Up Next of the music that waits."
                : $"{what} was added to Up Next of the video that waits.");
        return new(NextInsertionOutcome.Queued, waits, !waits ? $"{what} plays next."
            : lanes.Parked!.Lane == MediaLane.Music ? $"{what} plays next when you return to the music."
            : $"{what} plays next when you return to the video.");

        bool Takes(MediaLane lane, string? plays) => plays is not null
            && (song ? lane == MediaLane.Music || MediaFormats.IsAudio(plays) : lane == MediaLane.Video);
    }
}
