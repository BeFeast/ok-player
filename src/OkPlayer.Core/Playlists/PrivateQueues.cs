using System.Runtime.CompilerServices;

namespace OkPlayer.Core.Playlists;

/// <summary>Remembers which queues of the player were there in a private session. They cannot be saved as a playlist, also
/// when the session is over. Call it from the UI thread.</summary>
public sealed class PrivateQueues
{
    private readonly ConditionalWeakTable<Playlist, object> _queues = new();
    private bool _unlisted; // the file in front has no queue yet, and is one of these

    /// <summary>A file is in front whose folder is about to be listed.</summary>
    public void Opened() => _unlisted = false;

    /// <summary>The queue in front was there in a private session.</summary>
    /// <param name="front">Null while the folder of the file is still being listed.</param>
    public void Keep(Playlist? front)
    {
        if (front is null)
            _unlisted = true;
        else
            _queues.AddOrUpdate(front, front);
    }

    /// <summary>The viewer chose what is in front once more after the session, and its queue is one like any other.</summary>
    /// <param name="front">Null while the folder of the file is still being listed.</param>
    public void Release(Playlist? front)
    {
        if (front is null)
            _unlisted = false;
        else
            _queues.Remove(front);
    }

    /// <summary>The file in front has got its queue.</summary>
    public void Listed(Playlist queue)
    {
        if (_unlisted)
            Keep(queue);
        _unlisted = false;
    }

    /// <summary>The private session was switched.</summary>
    /// <param name="frontIsPrivate"><see cref="Ffi.QueueResume.Guest"/>: not for a queue that only waited during the session,
    /// of which nothing was played or changed.</param>
    /// <param name="parked">The queue that waits, or null.</param>
    public void PrivateChanged(bool isPrivate, Playlist? front, bool frontIsPrivate, ParkedLane? parked)
    {
        if (isPrivate)
            return;
        if (frontIsPrivate)
            Keep(front);
        if (parked is { Guest: true, Queue: { } queue })
            Keep(queue);
    }

    /// <summary>The queue in front was chosen when the private session had been switched <paramref name="then"/> times,
    /// and had to be read first. It belongs to the session it was chosen in as well as to the one it came in.</summary>
    /// <param name="now">How often it has been switched by now.</param>
    public void OpenedSince(int then, int now, Playlist? front)
    {
        if (then != now)
            Keep(front);
    }

    /// <summary>Whether the queue in front must not be saved.</summary>
    public bool Holds(Playlist? front) => front is null ? _unlisted : _queues.TryGetValue(front, out _);
}
