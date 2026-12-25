using OkPlayer.Core;
using OkPlayer.Core.Playlists;

namespace OkPlayer.Tests.Playlists;

/// <summary>A queue of a private session cannot be saved when the session is over.</summary>
public sealed class PrivateQueuesTests
{
    private readonly PrivateQueues _private = new();

    private static Playlist Queue() => new(["/a.mkv", "/b.mkv"], "/a.mkv", sort: false);

    private static ParkedLane Parked(Playlist queue, bool guest = true) => new(MediaLane.Video, "/a.mkv", queue) { Guest = guest };

    [Fact]
    public void What_was_in_front_and_parked_when_it_ended_stays_private_and_a_new_queue_is_not()
    {
        var (front, parked) = (Queue(), Queue());
        _private.PrivateChanged(isPrivate: true, front, frontIsPrivate: true, Parked(parked));
        Assert.False(_private.Holds(front));
        _private.PrivateChanged(isPrivate: false, front, frontIsPrivate: true, Parked(parked));
        Assert.True(_private.Holds(front));
        Assert.True(_private.Holds(parked));
        Assert.False(_private.Holds(Queue()));
    }

    /// <summary>It was put away for the session, and is back as it was.</summary>
    [Fact]
    public void A_queue_that_only_waited_during_the_session_can_be_saved()
    {
        var (front, parked) = (Queue(), Queue());
        _private.PrivateChanged(isPrivate: false, front, frontIsPrivate: false, Parked(parked, guest: false));
        Assert.False(_private.Holds(front));
        Assert.False(_private.Holds(parked));
    }

    [Fact]
    public void A_file_that_is_chosen_again_while_its_folder_is_listed_has_a_queue_that_can_be_saved()
    {
        _private.PrivateChanged(isPrivate: false, front: null, frontIsPrivate: true, parked: null);
        Assert.True(_private.Holds(null));
        _private.Release(null);
        var folder = Queue();
        _private.Listed(folder);
        Assert.False(_private.Holds(folder));
    }

    [Fact]
    public void A_queue_whose_only_entry_was_chosen_since_can_be_saved_and_another_cannot()
    {
        var (front, parked) = (Queue(), Queue());
        _private.PrivateChanged(isPrivate: false, front, frontIsPrivate: true, Parked(parked));
        _private.Release(front);
        Assert.False(_private.Holds(front));
        Assert.True(_private.Holds(parked));
    }

    [Theory]
    [InlineData(1, 2, true)]  // chosen in the private session, read after it
    [InlineData(1, 3, true)]
    [InlineData(2, 2, false)] // chosen after it
    public void A_playlist_that_was_read_across_the_switch_stays_private(int then, int now, bool held)
    {
        _private.PrivateChanged(isPrivate: false, front: null, frontIsPrivate: true, parked: null);
        _private.Opened(); // its first entry
        var queue = Queue();
        _private.OpenedSince(then, now, queue);
        Assert.Equal(held, _private.Holds(queue));
    }

    [Fact]
    public void A_file_whose_folder_is_listed_after_the_switch_stays_private_with_its_folder()
    {
        _private.Opened();
        _private.OpenedSince(1, 2, front: null); // one dropped file; its folder is still being read
        Assert.True(_private.Holds(null));
        var folder = Queue();
        _private.Listed(folder);
        Assert.True(_private.Holds(folder));

        _private.Keep(null); // another one, whose folder could not be read
        _private.Opened(); // the next file, chosen afterwards
        Assert.False(_private.Holds(null));
        var next = Queue();
        _private.Listed(next);
        Assert.False(_private.Holds(next));
    }
}
