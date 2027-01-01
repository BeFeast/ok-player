using System.Diagnostics;
using OkPlayer.App.Services;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Up Next from one start of the player to the next, through the real library and the disk.</summary>
public sealed class QueueResumeTests : IDisposable
{
    /// <summary>Only a step that never happens uses this up.</summary>
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(40);

    private readonly string _profile = Directory.CreateTempSubdirectory("okp-queue-").FullName;
    private readonly List<string> _log = [];
    private readonly string[] _files;

    public QueueResumeTests()
    {
        _files = [.. new[] { "a.mkv", "Фильм.mkv", "c.mkv" }.Select(name => Path.Combine(_profile, name))];
        foreach (string file in _files)
            File.WriteAllText(file, "media");
    }

    public void Dispose() => TestFolder.Delete(_profile);

    private bool Saved => File.Exists(Path.Combine(_profile, "queue-resume.json"));

    private Playlist Queue() => new(_files, _files[1], sort: false);

    private static FrontQueue Playing(Playlist queue) => new(queue, queue.Current, 77.5, AutoAdvance: true);

    private QueueResume Start(bool named = false, bool privateSession = false, bool resume = true)
    {
        var start = new QueueResume(_profile, _log.Add);
        start.Launch(named, privateSession, resume);
        Assert.Empty(_log); // the library is there and answers
        return start;
    }

    private static void Quit(QueueResume player, FrontQueue front, bool privateSession = false, bool resume = true)
    {
        player.Quit(front, privateSession, resume, Limit);
        player.Finish();
        player.Dispose();
    }

    private void Leave()
    {
        Quit(Start(named: true), Playing(Queue()));
        Assert.True(Saved);
    }

    private static ResumedQueue? Taken(QueueResume player)
    {
        player.PlayerReady();
        var clock = Stopwatch.StartNew();
        while (player.Reading)
        {
            if (player.Take() is { } queue)
                return queue;
            Assert.True(clock.Elapsed < Limit, "The queue was never read.");
            Thread.Sleep(2);
        }
        return null;
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_private_replacement_returns_the_public_queue_even_without_disk_resume(bool resume)
    {
        using var player = Start(resume: resume);
        var original = Queue();
        Assert.True(player.HoldLocal(Playing(original), resume));
        if (resume)
            Assert.True(SpinWait.SpinUntil(() => Saved, Limit));
        else
            Assert.False(Saved);
        player.PrivateChanged(true);
        player.Cancel();
        player.QueueOpened(privateSession: true);
        var guest = new Playlist([_files[2]], _files[2], sort: false);
        Assert.False(player.HoldLocal(Playing(guest), resume));
        player.Cancel();
        var back = player.PrivateChanged(false);
        Assert.NotNull(back);
        Assert.Equal(original.Items, back.Playlist.Items);
        Assert.Equal(1, back.Playlist.CurrentIndex);
        Assert.Equal(77.5, back.Position);
        Assert.False(player.Guest);
        Assert.False(player.Withheld);
        Assert.False(Saved);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Private_toggle_only_requests_a_reload_if_the_video_closed(bool closed)
    {
        using var player = Start();
        var original = Queue();
        Assert.True(player.HoldLocal(Playing(original), resume: true));
        Assert.Null(player.PrivateChanged(true));
        Assert.True(SpinWait.SpinUntil(() => Saved, Limit));
        Assert.False(player.ReturnsLocal);
        if (closed)
            player.Cancel();
        Assert.Equal(closed, player.ReturnsLocal);
        var back = player.PrivateChanged(false);
        Assert.False(player.ReturnsLocal);
        Assert.NotNull(back);
        Assert.Equal(!closed, back.ContinuesLocal);
        Assert.Equal(original.Items, back.Playlist.Items);
        Assert.False(Saved);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void An_uninterrupted_video_keeps_its_public_completion_on_return(bool alreadyFinished)
    {
        using var player = Start();
        var queue = Queue();
        player.ReachedEnd = alreadyFinished;
        Assert.True(player.HoldLocal(Playing(queue), resume: false));
        player.PrivateChanged(true);

        // The restored state belongs to the start of the session.
        player.ReachedEnd = !alreadyFinished;
        Assert.True(player.PrivateChanged(false)!.ContinuesLocal);
        Assert.Equal(alreadyFinished, player.ReachedEnd);
    }

    [Fact]
    public void A_guest_video_latches_eof_even_during_private_playback()
    {
        using var player = Start();
        player.PrivateChanged(true);
        player.NaturalEnd(_files[2], MediaLane.Video);
        Assert.True(player.ReachedEnd);
    }

    [Theory]
    [InlineData(2, true)]  // Last row.
    [InlineData(1, false)] // Auto-advance disabled, even with another row.
    public void Private_local_eof_requests_a_paused_reload_without_advancing(int index, bool autoAdvance)
    {
        using var player = Start();
        var queue = new Playlist(_files, _files[index], sort: false);
        Assert.True(player.HoldLocal(new FrontQueue(queue, queue.Current, 37, autoAdvance), resume: false));
        player.PrivateChanged(true);

        player.NaturalEnd(queue.Current, MediaLane.Video);
        Assert.True(player.ReturnsLocal);
        var back = player.PrivateChanged(false);
        Assert.NotNull(back);
        Assert.False(back.ContinuesLocal);
        Assert.Equal(index, back.Playlist.CurrentIndex);
        Assert.Equal(37.0, back.Position);
        Assert.Equal(autoAdvance, back.AutoAdvance);
    }

    [Fact]
    public void Private_local_queue_is_public_again_and_can_be_saved()
    {
        var player = Start();
        var original = Queue();
        var saved = new OkPlayer.Core.Playlists.PrivateQueues();
        Assert.True(player.HoldLocal(Playing(original), resume: true));
        player.PrivateChanged(true);
        Assert.False(player.ReturnsLocal);
        var returned = player.PrivateChanged(false);
        var front = returned?.Playlist ?? original;
        saved.PrivateChanged(false, front, player.Guest, parked: null);
        Assert.False(saved.Holds(front));
        Assert.False(player.Withheld);
        Quit(player, Playing(front));
        using var next = Start();
        Assert.Equal(original.Items, Taken(next)!.Playlist.Items);
    }

    [Fact]
    public void Private_local_up_next_edits_restore_public_rows_and_modes()
    {
        using var player = Start();
        var front = Playlist.Restore(_files, 1, [1, 2, 0], RepeatMode.All);
        Assert.True(player.HoldLocal(Playing(front) with { AutoAdvance = false }, resume: true));
        player.PrivateChanged(true);
        Assert.True(front.RemoveMedia(_files[0]));
        front.Repeat = RepeatMode.Off;
        front.Shuffle = false;
        Assert.False(player.ReturnsLocal);
        var back = player.PrivateChanged(false);
        Assert.NotNull(back);
        Assert.Equal(_files, back.Playlist.Items);
        Assert.Equal(RepeatMode.All, back.Playlist.Repeat);
        Assert.Equal(new[] { 1, 2, 0 }, back.Playlist.ShuffledOrder);
        Assert.False(back.AutoAdvance);
    }

    [Fact]
    public void Private_local_history_edits_only_remove_matching_rows()
    {
        using var player = Start();
        var original = Queue();
        Assert.True(player.HoldLocal(Playing(original), resume: true));
        player.PrivateChanged(true);
        Assert.True(SpinWait.SpinUntil(() => Saved, Limit));
        player.HistoryRemoved([Path.Combine(_profile, "unrelated.mkv")], original);
        Assert.True(Saved);
        player.HistoryRemoved([_files[2]], original);
        player.Cancel();
        Assert.Equal(_files[..2], player.PrivateChanged(false)!.Playlist.Items);
    }

    [Theory]
    [InlineData(false, 77.5)]
    [InlineData(true, 101)]
    public void Private_local_place_is_public_only_after_playing_again(bool plays, double expected)
    {
        var player = Start();
        var original = Queue();
        Assert.True(player.HoldLocal(Playing(original), resume: true));
        player.PrivateChanged(true);
        player.PrivateChanged(false);
        if (plays)
            player.LocalPlayed(_files[1], 101);
        Quit(player, Playing(original) with { Position = 101 });
        using var next = Start();
        Assert.Equal(expected, Taken(next)!.Position);
    }

    [Fact]
    public void Private_local_quit_checkpoint_loses_a_file_trashed_after_quit()
    {
        using var player = Start();
        var original = Queue();
        Assert.True(player.HoldLocal(Playing(original), resume: true));
        player.PrivateChanged(true);
        player.Quit(Playing(original), privateSession: true, resume: true, Limit);
        player.FileLeft(_files[2]);
        player.Finish();
        using var next = Start();
        Assert.Equal(_files[..2], Taken(next)!.Playlist.Items);
    }

    [Fact]
    public void Private_local_history_restores_recording_without_saving_private_playback()
    {
        string path = _files[0];
        var history = new HistoryService(Path.Combine(_profile, "history.json"));
        history.Opened(path, byViewer: true);
        history.Loaded();
        history.Record(path, 37, 120, subtitleId: 1, audioId: 2);
        Assert.True(history.AddBookmark(path, 30));
        Assert.True(history.PreparePrivateLocal(path));
        history.Private = true;
        history.Record(path, 0, 120, finished: true, subtitleId: 8, audioId: 9);
        Assert.False(history.RemoveBookmark(path, 30));
        Assert.False(history.AddBookmark(path, 65));
        Assert.Equal("Private session — bookmark not saved",
            HistoryFormat.NotAddedLabel(history.Private, history.IsRemoved(path), history.IsFromPrivate(path), "bookmark"));
        history.Private = false;
        history.ResumePublicLocal(subtitle: 8, audio: 9, position: 65);
        history.PublicPlaybackAdvanced(path, 65);
        history.Record(path, 65, 120, subtitleId: 8, audioId: 9);

        var beforePlay = history.Get(path)!;
        Assert.Equal((37d, false, (int?)1, (int?)2), (beforePlay.Position, beforePlay.Finished, beforePlay.SubtitleId, beforePlay.AudioId));
        Assert.Equal([30d], history.GetBookmarks(path));
        Assert.True(history.AddBookmark(path, 65));
        history.PublicPlaybackAdvanced(path, 70);
        history.Record(path, 70, 120, subtitleId: 3, audioId: 9);
        Assert.Equal(70d, history.Get(path)!.Position);
        Assert.Equal(3, history.Get(path)!.SubtitleId);
        Assert.Equal(2, history.Get(path)!.AudioId);
        history.Record(path, 0, 120, finished: true, subtitleId: 3, audioId: 4);
        Assert.True(history.Get(path)!.Finished);
        Assert.Equal(4, history.Get(path)!.AudioId);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Private_local_history_does_not_release_a_guest_or_removed_file(bool guest)
    {
        string path = _files[0];
        var history = new HistoryService(Path.Combine(_profile, "history.json"));
        history.Private = guest;
        history.Opened(path, byViewer: true);
        history.Loaded();
        if (!guest)
            history.Record(path, 37, 120);
        Assert.Equal(!guest, history.PreparePrivateLocal(path));
        history.Private = true;
        if (!guest)
            Assert.Equal(HistoryEditResult.Done, history.Remove(path));
        history.Private = false;
        history.ResumePublicLocal(subtitle: null, audio: null);
        Assert.False(history.Records(path));
        Assert.False(history.AddBookmark(path, 65));
    }

    [Fact]
    public void Clear_history_in_private_drops_the_public_copy_and_checkpoint()
    {
        using var player = Start();
        Assert.True(player.HoldLocal(Playing(Queue()), resume: true));
        player.PrivateChanged(true);
        Assert.True(SpinWait.SpinUntil(() => Saved, Limit));
        player.HistoryCleared();
        Assert.False(Saved);
        Assert.Null(player.PrivateChanged(false));
    }

    [Fact]
    public void The_next_start_has_the_same_queue_entry_order_and_place_once()
    {
        string[] items = [_files[0], _files[1], _files[0], _files[2]];
        var left = Playlist.Restore(items, 2, [3, 2, 0, 1], RepeatMode.All);
        Quit(Start(), new FrontQueue(left, _files[0], 77.5, AutoAdvance: false));

        using var next = Start();
        var back = Taken(next);
        Assert.NotNull(back);
        Assert.Equal(items, back.Playlist.Items);
        Assert.Equal(2, back.Playlist.CurrentIndex);
        Assert.Equal([3, 2, 0, 1], back.Playlist.ShuffledOrder);
        Assert.Equal(RepeatMode.All, back.Playlist.Repeat);
        Assert.False(back.AutoAdvance);
        Assert.Equal(77.5, back.Position);

        using var third = Start();
        Assert.Null(Taken(third));
    }

    [Theory]
    [InlineData(MediaLane.Music)]
    [InlineData(MediaLane.Video)]
    public void The_next_start_knows_an_album_from_a_film(MediaLane lane)
    {
        Quit(Start(), Playing(Queue()) with { Lane = lane });

        using var next = Start();
        Assert.Equal(lane, Taken(next)!.Lane);
    }

    [Fact]
    public void A_queue_that_was_parked_is_kept_or_not_as_it_was_before()
    {
        var player = Start();
        player.QueueOpened(privateSession: true);
        bool film = player.Withheld;
        player.QueueOpened(privateSession: false); // a song
        bool song = player.Withheld;
        Assert.Equal((true, false), (film, song));

        player.QueueReturned(film);
        Quit(player, Playing(Queue()));
        Assert.False(Saved);

        player = Start();
        player.QueueOpened(privateSession: true);
        player.QueueReturned(song);
        Quit(player, Playing(Queue()));
        Assert.True(Saved);
    }

    [Fact]
    public void A_file_whose_folder_is_still_listed_comes_back_alone()
    {
        Quit(Start(), new FrontQueue(null, _files[2], 5, AutoAdvance: true));

        using var next = Start();
        var back = Taken(next);
        Assert.Equal([_files[2]], back!.Playlist.Items);
        Assert.Equal(5, back.Position);
    }

    [Fact]
    public void A_start_with_a_file_or_with_resume_off_drops_the_queue()
    {
        Leave();
        using (var player = Start(named: true))
            Assert.Null(Taken(player));
        Assert.False(Saved);

        Leave();
        using (var player = Start(resume: false))
            Assert.Null(Taken(player));
        Assert.False(Saved);
    }

    [Fact]
    public void A_private_start_neither_shows_nor_loses_the_queue()
    {
        Leave();
        var player = Start(privateSession: true);
        Assert.Null(Taken(player));
        Quit(player, Playing(Queue()), privateSession: true);

        using var next = Start();
        Assert.NotNull(Taken(next));
    }

    [Fact]
    public void What_opens_first_or_leaves_History_wins_over_a_queue_still_being_read()
    {
        Action<QueueResume>[] ways =
        [
            player =>
            {
                player.Cancel();
                player.QueueOpened(privateSession: false);
            },
            player => player.HistoryCleared(),
            player => player.HistoryRemoved([_files[0]], null),
        ];
        foreach (var way in ways)
        {
            Leave();
            var player = Start();
            Assert.True(player.Reading);
            way(player);
            Assert.False(player.Reading);
            Assert.Null(Taken(player));
            Quit(player, new FrontQueue(null, null, null, AutoAdvance: true));
            Assert.False(Saved);
        }
    }

    /// <summary>In the session it does not come. Whether it is there after that depends on whether its disk had answered, so
    /// that is a test of the core, which can hold the answer back.</summary>
    [Fact]
    public void A_private_session_wins_over_a_queue_still_being_read()
    {
        Leave();
        var player = Start();
        Assert.True(player.Reading);
        player.PrivateChanged(true);
        Assert.False(player.Reading);
        Assert.Null(Taken(player));
        Quit(player, new FrontQueue(null, null, null, AutoAdvance: true), privateSession: true);
    }

    [Fact]
    public void A_file_in_the_Recycle_Bin_takes_only_its_entry_from_a_queue_still_being_read()
    {
        Leave();
        var player = Start();
        player.FileLeft(_files[0].ToUpperInvariant()); // Windows reads no case in names
        player.FileLeft(_files[0]);
        player.HistoryRemoved([_files[0]], null); // its entry goes too
        player.FilesLeft();
        Quit(player, new FrontQueue(null, null, null, AutoAdvance: true));

        using var next = Start();
        Assert.Equal(_files[1..], Taken(next)!.Playlist.Items);

        // What the viewer removes from History afterwards takes the queue along, as ever.
        Leave();
        player = Start();
        player.HistoryRemoved([_files[0]], null);
        Quit(player, new FrontQueue(null, null, null, AutoAdvance: true));
        Assert.False(Saved);
    }

    /// <summary>The disk is full, say, and the entry stays. The viewer restores the file, and then removes the entry.</summary>
    [Fact]
    public async Task What_the_viewer_removes_counts_also_after_the_Recycle_Bin_when_History_could_not_be_saved()
    {
        Leave();
        var player = Start();
        var trash = new HistoryTrash(new Bin(), _ => HistoryEditResult.NotSaved, _ => null, _ => player.FileLeft(_files[0]), over: player.FilesLeft);
        TrashOutcome outcome = await trash.MoveAsync(@"C:\films\a.mkv", () => Task.FromResult(true)); // a name for any system
        Assert.Equal(TrashEnd.MovedHistoryNotSaved, outcome.End);
        Assert.Equal(_files[1..], Taken(player)!.Playlist.Items);

        var queue = Queue();
        player.HistoryRemoved([_files[0]], queue);
        Quit(player, Playing(queue));
        Assert.False(Saved);
    }

    private sealed class Bin : IRecycleBin
    {
        private static readonly TrashFacts Film = new(Size: 1, BinRoom: 1000, File: new FileIdentity(1, 7, 0));

        public TrashFacts Look(string path) => Film;

        public RecycleResult Recycle(string path, FileIdentity? expected) => RecycleResult.InBin;
    }

    /// <summary>Only what the viewer opens outside of a private session replaces a queue that nobody has seen.</summary>
    [Theory]
    [InlineData("an empty window is closed", true)]
    [InlineData("a film of a private session is closed after it", true)]
    [InlineData("the queue of a private session moves on after it", true)]
    [InlineData("a film chosen in a private session opens after it", true)]
    [InlineData("a film opens after a private session", false)]
    public void What_a_private_session_opened_goes_without_the_queue_that_was_not_shown(string what, bool stays)
    {
        Leave();
        var player = Start();
        int before = player.PrivateSwitches;
        if (!what.StartsWith("an empty", StringComparison.Ordinal))
        {
            player.PrivateChanged(true);
            before = player.PrivateSwitches;
            player.Cancel();
            player.QueueOpened(privateSession: true);
            player.PrivateChanged(false);
        }
        if (what.StartsWith("a film chosen", StringComparison.Ordinal))
            player.OpensAcross(before);
        player.Cancel(); // it is closed, or its next entry opens, or something else
        // As the player does it: a step within the queue in front opens no new one.
        bool steps = what.Contains(" moves on ", StringComparison.Ordinal);
        if (what.Contains(" opens ", StringComparison.Ordinal) || (steps && !player.GoesOn(Queue(), _files[2], inQueue: true)))
            player.QueueOpened(privateSession: false);
        if (what.StartsWith("a film chosen", StringComparison.Ordinal))
            player.OpenedSince(before);
        Assert.Equal(stays, Saved); // as when the player crashes now
        Quit(player, stays ? Playing(Queue()) with { Source = null } : new FrontQueue(null, null, null, AutoAdvance: true));
        Assert.Equal(stays, Saved);

        using var next = Start();
        Assert.Equal(stays ? _files : null, Taken(next)?.Playlist.Items);
    }

    [Fact]
    public void A_queue_closed_before_it_was_shown_is_there_the_next_time()
    {
        Leave();
        Quit(Start(), new FrontQueue(null, null, null, AutoAdvance: true));

        using var next = Start();
        Assert.Equal(_files, Taken(next)!.Playlist.Items);
    }

    [Fact]
    public void Private_forgotten_and_stopped_media_do_not_come_back()
    {
        var queue = Queue();
        var ways = new (string Way, Action<QueueResume> Leave, FrontQueue Front)[]
        {
            ("after a private session", player =>
            {
                player.PrivateChanged(true);
                player.QueueOpened(privateSession: true);
                player.PrivateChanged(false);
            }, Playing(queue)),
            ("chosen in a private session", player =>
            {
                player.PrivateChanged(true);
                int switches = player.PrivateSwitches;
                player.PrivateChanged(false);
                player.QueueOpened(privateSession: false);
                player.OpenedSince(switches);
            }, Playing(queue)),
            ("History cleared", player => player.HistoryCleared(), Playing(queue)),
            ("an entry removed", player => player.HistoryRemoved([_files[2].ToUpperInvariant()], queue), Playing(queue)),
            ("removed while the folder is listed", player => player.HistoryRemoved([_files[2]], null),
                new FrontQueue(null, _files[0], 5, AutoAdvance: true)),
            ("nothing plays", _ => { }, Playing(queue) with { Source = null }),
            ("something else plays", _ => { }, Playing(queue) with { Source = _files[0] }),
            ("a name that is not Unicode", _ => { }, Playing(new Playlist([_files[0], "\ud800.mkv"], _files[0], sort: false))),
        };
        foreach (var (way, leave, front) in ways)
        {
            var player = Start();
            leave(player);
            Quit(player, front);
            Assert.False(Saved, way);
        }
        Quit(Start(), Playing(queue), privateSession: true);
        Assert.False(Saved);
        Quit(Start(), Playing(queue), resume: false);
        Assert.False(Saved);
    }

    [Fact]
    public void A_new_queue_after_a_private_session_and_one_without_the_removed_file_are_kept()
    {
        var player = Start();
        player.PrivateChanged(true);
        player.PrivateChanged(false);
        int switches = player.PrivateSwitches;
        player.QueueOpened(privateSession: false);
        player.OpenedSince(switches);
        player.HistoryRemoved([Path.Combine(_profile, "other.mkv")], Queue());
        Quit(player, Playing(Queue()));
        Assert.True(Saved);
    }

    private string Waiting => Path.Combine(_profile, "queue-resume-jellyfin.json");

    /// <summary>The player was closed in a Jellyfin title between two files.</summary>
    private void LeaveInJellyfin() => File.WriteAllText(Waiting, $$$"""
        {"version":3,"index":1,"position":77.5,"playback":{"repeat":"off","auto_advance":true,"order":[]},"paths":[
          {{{System.Text.Json.JsonSerializer.Serialize(_files[0])}}},
          {"jellyfin":{"profile":"{{{new string('a', 64)}}}","item":"6f9619ff-8b86-4011-b42d-00c04fc964ff","edition":"e1"}},
          {{{System.Text.Json.JsonSerializer.Serialize(_files[2])}}}]}
        """);

    [Fact]
    public void The_next_badge_marks_the_core_step_past_an_unavailable_jellyfin_row()
    {
        LeaveInJellyfin();
        using var player = Start();
        var list = Taken(player)!.Playlist;
        Assert.True(list.SetCurrent(_files[0]));
        var rows = new UpNextRows(new QueueSearch((_, _) => true), _ => null, _ => false);
        var steps = player.PlayableSteps(list);
        rows.Show(list, steps.Next);
        Assert.Equal<(int?, int?)>((2, null), steps);
        Assert.Equal(_files[2], list.Items[Assert.Single(rows, row => row.HasNextBadge).Index]);
        Assert.Equal(0, list.CurrentIndex);

        Assert.True(list.SetCurrent(_files[2]));
        steps = player.PlayableSteps(list);
        rows.Show(list, steps.Next);
        Assert.Equal<(int?, int?)>((null, 0), steps);
        Assert.DoesNotContain(rows, row => row.HasNextBadge);
    }

    [Fact]
    public void The_next_badge_and_cursor_follow_the_same_duplicate_occurrence()
    {
        using var player = Start(named: true);
        const string repeated = "\ud800.mkv"; // Windows paths can contain an unpaired surrogate.
        var list = Playlist.Restore([repeated, _files[1], repeated], 0, [0, 2, 1], RepeatMode.All);
        var rows = new UpNextRows(new QueueSearch((_, _) => true), _ => null, _ => false);
        int next = Assert.IsType<int>(player.PlayableSteps(list).Next);
        rows.Show(list, next);
        Assert.Equal(2, Assert.Single(rows, row => row.HasNextBadge).Index);

        Assert.True(list.SetCurrent(list.Items[next], next));
        Assert.Equal(2, list.CurrentIndex);
        Assert.Equal(1, player.PlayableSteps(list).Next);
    }

    [Fact]
    public void A_queue_that_stopped_in_a_Jellyfin_title_waits_and_starts_where_it_was()
    {
        LeaveInJellyfin();
        using var player = Start();
        var back = Taken(player)!;
        Assert.Equal((true, 77.5, 1), (back.Waits, back.Position, back.Playlist.CurrentIndex));
        string row = back.Playlist.Current!;
        Assert.True(OkPlayer.Core.Jellyfin.JellyfinPlayback.IsStream(row));

        Assert.Empty(player.JellyfinRows(back.Playlist, new string('b', 64), []));
        var asked = Assert.IsType<PlaylistSource.Jellyfin>(
            Assert.Single(player.JellyfinRows(back.Playlist, new string('a', 64), [])));
        Assert.Equal((new string('a', 64), Guid.Parse("6f9619ff-8b86-4011-b42d-00c04fc964ff"), "e1"),
            (asked.Profile, asked.Item, asked.Edition));
        const string stream = "okpjellyfin://1/Jellyfin.mkv";
        var answer = player.Answered([stream], back.Playlist)!;
        Assert.Equal(new QueueRowChange(row, stream), Assert.Single(answer.Rows));
        Assert.Equal(77.5, answer.Start);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Signing_out_in_private_only_retires_the_jellyfin_rows(bool shuffled)
    {
        const string stream = "okpjellyfin://1/Jellyfin.mkv";
        LeaveInJellyfin();
        using var player = Start();
        var list = Taken(player)!.Playlist;
        string row = list.Current!;
        Assert.Single(player.JellyfinRows(list, new string('a', 64), []));
        Assert.NotNull(player.Answered([stream], list));
        Assert.True(list.Rename(row, stream));
        player.Cancel(); // The authorized row opened.
        list = Playlist.Restore(list.Items, 1, shuffled ? [0, 2, 1] : [], RepeatMode.One);
        Assert.True(player.HoldLocal(Playing(list), resume: true));
        Assert.True(SpinWait.SpinUntil(() => File.Exists(Waiting), Limit));
        player.PrivateChanged(true);
        player.JellyfinSignedOut(new MediaLanes(), path => path, _ => false);
        Assert.True(player.ReturnsLocal);
        Assert.False(File.Exists(Waiting));
        var back = Assert.IsType<ResumedQueue>(player.PrivateChanged(false));
        Assert.Equal(new[] { _files[0], _files[2] }, back.Playlist.Items);
        Assert.Equal(shuffled ? 0 : 1, back.Playlist.CurrentIndex);
        Assert.Equal(shuffled ? new[] { 0, 1 } : Array.Empty<int>(), back.Playlist.ShuffledOrder);
        Assert.Equal(RepeatMode.One, back.Playlist.Repeat);
        Assert.Equal(0.0, back.Position);
        Assert.False(back.ContinuesLocal);
        Assert.False(back.Waits);
        Assert.Empty(player.JellyfinRows(list, new string('b', 64), []));
        player.Finish();
        Assert.False(File.Exists(Waiting));
        using var restarted = Start();
        Assert.Null(Taken(restarted));
    }

    [Theory]
    [InlineData(MediaLane.Video, "okpjellyfin://1/Jellyfin.mkv")]
    [InlineData(MediaLane.Music, "okpjellyfin://1/Music.audio")]
    public void Private_Jellyfin_return_waits_for_the_right_account(MediaLane lane, string stream)
    {
        LeaveInJellyfin();
        using var player = Start();
        var list = Taken(player)!.Playlist;
        string row = list.Current!;
        Assert.Single(player.JellyfinRows(list, new string('a', 64), []));
        Assert.NotNull(player.Answered([stream], list));
        Assert.True(list.Rename(row, stream));
        player.Cancel(); // The authorized row opened.
        Assert.True(player.HoldLocal(Playing(list) with { Lane = lane }, resume: true));
        player.PrivateChanged(true);
        player.Cancel();
        Assert.True(player.ReturnsLocal);
        var back = Assert.IsType<ResumedQueue>(player.PrivateChanged(false));
        Assert.True(back.Waits);
        Assert.Equal(lane, back.Lane);
        Assert.NotEqual(stream, back.Playlist.Current);
        Assert.Empty(player.JellyfinRows(back.Playlist, new string('b', 64), []));
        Assert.Single(player.JellyfinRows(back.Playlist, new string('a', 64), []));
        Assert.Equal(77.5, player.Answered(["okpjellyfin://2/fresh"], back.Playlist)!.Start);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void Private_Jellyfin_eof_returns_at_the_public_place_with_a_fresh_grant(bool lastRow)
    {
        const string stream = "okpjellyfin://1/Jellyfin.mkv";
        LeaveInJellyfin();
        using var player = Start();
        var waiting = Taken(player)!.Playlist;
        Assert.Single(player.JellyfinRows(waiting, new string('a', 64), []));
        Assert.NotNull(player.Answered([stream], waiting));
        player.Cancel();
        var list = new Playlist(lastRow ? [_files[0], stream] : [stream, _files[0]], stream, sort: false);
        Assert.True(player.HoldLocal(new FrontQueue(list, stream, 35, AutoAdvance: lastRow), resume: false));
        player.PrivateChanged(true);

        player.NaturalEnd(stream, MediaLane.Video);
        Assert.True(player.ReturnsLocal);
        var back = Assert.IsType<ResumedQueue>(player.PrivateChanged(false));
        Assert.False(back.ContinuesLocal);
        Assert.True(back.Waits);
        Assert.Equal(list.CurrentIndex, back.Playlist.CurrentIndex);
        Assert.Equal(lastRow, back.AutoAdvance);
        Assert.NotEqual(stream, back.Playlist.Current);
        Assert.Single(player.JellyfinRows(back.Playlist, new string('a', 64), []));
        Assert.Equal(35.0, player.Answered(["okpjellyfin://2/fresh"], back.Playlist)!.Start);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void Private_Jellyfin_sign_out_preserves_the_local_queue(bool displaced)
    {
        const string stream = "okpjellyfin://1/Jellyfin.mkv";
        using var player = Start();
        var list = Playlist.Restore([_files[0], stream, _files[1], _files[2]], 2, [2, 1, 3, 0], RepeatMode.All);
        Assert.True(player.HoldLocal(Playing(list), resume: false));
        player.PrivateChanged(true);
        if (displaced)
            player.Cancel();

        player.JellyfinSignedOut(new MediaLanes(), path => path, _ => false);
        var back = Assert.IsType<ResumedQueue>(player.PrivateChanged(false));
        Assert.Equal(_files, back.Playlist.Items);
        Assert.Equal(new[] { 1, 2, 0 }, back.Playlist.ShuffledOrder);
        Assert.Equal(1, back.Playlist.CurrentIndex);
        Assert.Equal(77.5, back.Position);
        Assert.Equal(!displaced, back.ContinuesLocal);
    }

    [Fact]
    public void A_queue_that_still_waits_is_kept_again_also_over_a_private_session()
    {
        LeaveInJellyfin();
        var player = Start();
        var list = Taken(player)!.Playlist;
        player.SetAside(); // under a song
        player.Cancel();
        Assert.True(File.Exists(Waiting));
        player.Restoring(list.Current!, 77.5); // back again
        var waiting = new ParkedLane(MediaLane.Video, list.Current!, list) { Position = 77.5 };
        player.PrivateChanged(true, waiting);
        player.Cancel(); // a file opens in it, and is closed after it
        player.PrivateChanged(false);
        player.Cancel();
        Assert.True(File.Exists(Waiting));
        player.GiveBack(waiting, parked: false);
        Assert.False(player.Withheld);
        Quit(player, new FrontQueue(list, null, null, AutoAdvance: true));

        player = Start();
        var back = Taken(player)!;
        Assert.Equal((true, 77.5), (back.Waits, back.Position));
        player.HistoryRemoved([_files[0]], back.Playlist);
        Assert.False(File.Exists(Waiting));
        Quit(player, new FrontQueue(back.Playlist, null, null, AutoAdvance: true));
        Assert.False(File.Exists(Waiting));
    }

    /// <summary>A virus scanner or a backup: on Windows nobody can remove or replace what it reads.</summary>
    private static FileStream Hold(string path) => new(path, FileMode.Open, FileAccess.Read, FileShare.Read);

    [Theory]
    [InlineData("a start with a file")]
    [InlineData("something opens")]
    [InlineData("History is cleared")]
    [InlineData("a newer queue")]
    public void A_document_that_another_program_holds_is_removed_later(string way)
    {
        string page = "https://www.youtube.com/watch?v=SameVideo01";
        string shared = Path.Combine(_profile, "queue-resume.json");
        string waiting = Path.Combine(_profile, "queue-resume-youtube.json");
        Leave();
        byte[] old = File.ReadAllBytes(shared);
        Quit(Start(named: true), Playing(new Playlist([page], page, sort: false)));
        Assert.True(File.Exists(waiting));
        bool newer = way == "a newer queue";
        if (newer)
        {
            File.WriteAllBytes(shared, old);
            File.SetLastWriteTimeUtc(shared, DateTime.UtcNow.AddHours(-1));
        }

        string held = newer ? shared : waiting;
        bool atStart = newer || way == "a start with a file";
        QueueResume? player = null;
        if (!atStart)
        {
            player = Start();
            Assert.True(Taken(player)!.WaitsForPlay);
        }
        using (Hold(held))
        {
            if (player is null)
                player = Start(named: !newer);
            else if (way == "something opens")
            {
                player.Cancel();
                player.QueueOpened(privateSession: false);
            }
            else
                player.HistoryCleared();
            Assert.True(!OperatingSystem.IsWindows() || File.Exists(held)); // it was refused
        }
        player.PrivateChanged(true); // its quit writes nothing in place of the document
        Quit(player, new FrontQueue(null, null, null, AutoAdvance: true), privateSession: true);
        Assert.False(File.Exists(held));
    }

    [Fact]
    public void A_write_that_takes_longer_than_the_limit_leaves_nothing()
    {
        var player = Start();
        player.Quit(Playing(Queue()), privateSession: false, resume: true, TimeSpan.Zero);
        player.Finish();
        player.Dispose();
        Assert.False(Saved);
    }
}
