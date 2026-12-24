using System.Collections.Generic;
using System.Linq;

namespace OkPlayer.Core.Music;

public enum MusicInsertionOutcome
{
    Queued,
    /// <summary>All of it is there already.</summary>
    AlreadyQueued,
    /// <summary>No music plays or waits, so there is no queue to put it in.</summary>
    NoMusic,
}

/// <summary>Songs put into the music queue from the library, by "Play Next" or "Add to Queue". Nothing starts, stops or
/// comes to the front by it. As on Linux (<c>music_lane.rs</c>), the queue is the one in front when that is music, else
/// the music that waits behind a film; the queue of a film never gets a song.</summary>
/// <param name="Waits">The queue is the one that waits.</param>
/// <param name="Message">What to tell the user.</param>
public sealed record MusicInsertion(MusicInsertionOutcome Outcome, bool Waits, string Message)
{
    /// <param name="front">The queue in front, or null when nothing is open.</param>
    public static MusicInsertion Insert(
        MediaLanes lanes, Playlist? front, IReadOnlyList<MusicSong> songs, QueueInsertMode mode)
    {
        bool waits = lanes.Active != MediaLane.Music || front is null;
        Playlist? queue = !waits ? front : lanes.Parked is { Lane: MediaLane.Music } parked ? parked.Queue : null;
        if (queue?.Current is not { } current)
            return new(MusicInsertionOutcome.NoMusic, false,
                "No music is playing. Play something from here first, then add to its queue.");
        if (queue.QueueInsert(current, songs.Select(song => song.Path), mode) is not { } count)
            return new(MusicInsertionOutcome.AlreadyQueued, waits, "Already in the music queue.");

        string what = songs.Count == 1 ? $"\u201C{songs[0].Title}\u201D" : count == 1 ? "1 song" : $"{count} songs";
        string plays = count == 1 ? "plays" : "play", was = count == 1 ? "was" : "were";
        return new(MusicInsertionOutcome.Queued, waits, (mode, waits) switch
        {
            (QueueInsertMode.PlayNext, false) => $"{what} {plays} next.",
            (QueueInsertMode.PlayNext, true) => $"{what} {plays} next when you return to the music.",
            (_, false) => $"{what} {was} added to the music queue.",
            (_, true) => $"{what} {was} added to the music that waits.",
        });
    }
}
