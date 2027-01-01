using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>A queue that was closed in a Jellyfin title: it is there at once, waits for the account, and then the title
/// is back, paused at its second (#1476).</summary>
public sealed class JellyfinQueueReturnTests : IDisposable
{
    private const string File = "/films/a.mkv";
    private static readonly string Song = Path.GetFullPath("/music/song.flac"); // with a drive on Windows, as the player names it
    private const double Left = 77.5;
    private static readonly string Mine = new('a', 64), Theirs = new('b', 64);

    private readonly JellyfinFixture _app = new();
    private readonly FakeQueueCore _core = new();
    private readonly Player _player;
    private readonly HistoryService _history = new(null);
    private readonly JellyfinQueue _titles;
    private readonly JellyfinQueueReturn _return;
    private readonly string _film, _later;
    private readonly HashSet<string> _refused = []; // items this account may not see
    private readonly HashSet<string> _gone = [];
    private string _profile = Mine;
    private bool _canPlay = true;
    private bool _away; // the server, when it is asked for a queue
    private int _streams;

    private FakeJellyfin Server => _app.Core;

    private QueueResume Resume => _core.Resume;

    public JellyfinQueueReturnTests()
    {
        _player = new Player();
        _titles = new JellyfinQueue(() => _app.Service, () => _canPlay) { History = _history };
        _return = new JellyfinQueueReturn(() => _app.Service, Resume, _titles, () => _canPlay, () => _app.Private, _player);
        (_player.Return, _player.Resume) = (_return, Resume);
        (_film, _later) = (_core.Row(Mine, 1), _core.Row(Mine, 2));
        Server["visibility"] = request => request.GetProperty("private_session").GetBoolean()
            ? """{"libraries":[]}"""
            : $$"""{"libraries":[],"viewing":true,"writable":true,"playlistProfile":"{{_profile}}"}""";
        Server["prepareplaylist"] = request =>
        {
            string[] items = [.. request.GetProperty("sources").EnumerateArray().Select(source => source.GetProperty("item").GetString()!)];
            if (_away || items.Any(_refused.Contains))
                return FakeJellyfin.Error("Jellyfin refused this title.");
            var streams = items.Select(item => $"\"okpjellyfin://s{++_streams}/{(_gone.Contains(item) ? "Unavailable" : "Jellyfin.mkv")}\"");
            return $$"""{"playlistBatch":"{{Guid.NewGuid()}}","playlistStreams":[{{string.Join(',', streams)}}]}""";
        };
        Server["captureplaylist"] = request =>
        {
            var entries = request.GetProperty("streams").EnumerateArray().Select((_, i) =>
                $$$"""{"label":"Film {{{i + 1}}}","source":{"kind":"jellyfin","profile":"{{{Mine}}}","item":"{{{Guid.NewGuid()}}}","edition":"e1"}}""");
            return $$"""{"playlistEntries":[{{string.Join(',', entries)}}]}""";
        };
        Server["activateplaylist"] = _ => "{}";
    }

    public void Dispose() => _app.Dispose();

    private static string Item(int number) => new Guid(number, 0, 0, new byte[8]).ToString();

    private void SaveSignIn() => _app.Store.Saved = new JellyfinSavedSession(FakeJellyfin.Server, FakeJellyfin.Token);

    /// <summary>The next start: a file, the film the player was closed in, and another film.</summary>
    private void Start(int index = 1)
    {
        var queue = _core.Take([File, _film, _later], index, Left);
        (_player.Queue, _player.Shown) = (queue.Playlist, queue.Playlist.Current);
        _player.Active = !queue.Waits;
        _return.CameBack(queue);
    }

    private async Task SettledAsync()
    {
        for (Task? asked = null; asked != _return.Asking;)
            await (asked = _return.Asking);
    }

    private async Task StartedAsync()
    {
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
    }

    private (string[] Items, string Current, double Position)? Quit(
        ParkedLane? parked = null, bool isPrivate = false, double? startsAt = null, double? keptPlace = null)
    {
        var front = _return.Close(parked, MediaLane.Video, autoAdvance: true, startsAt: startsAt, kept: keptPlace)
            ?? new FrontQueue(_player.Queue, _player.Active ? _player.Shown : null, _player.Place, AutoAdvance: true);
        Resume.Quit(front, isPrivate, resume: true, TimeSpan.FromSeconds(1));
        return _core.Kept;
    }

    [Fact]
    public Task A_missing_capture_name_does_not_hide_the_next_name() => Ui.RunAsync(async () =>
    {
        Server["captureplaylist"] = _ =>
            $$$"""{"playlistOmitted":[0],"playlistEntries":[{"label":"Later film","source":{"kind":"jellyfin","profile":"{{{Mine}}}","item":"{{{Item(2)}}}","edition":"e1"}}]}""";

        await StartedAsync();

        Assert.Equal("Jellyfin title", _titles.TitleOf(_player.Shown));
        Assert.Equal("Later film", _titles.TitleOf(_player.Queue!.Items[2]));
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public Task Sign_out_keeps_a_restored_film_parked_under_a_local_song(bool authorized) => Ui.RunAsync(async () =>
    {
        var lanes = new MediaLanes();
        _app.Service.SignedOut += () => Resume.JellyfinSignedOut(
            lanes, path => _titles.TitleOf(path) ?? path, _history.IsFromPrivate, _return.KeepsOnSignOut);
        if (authorized)
            await StartedAsync();
        else
        {
            Start();
            await SettledAsync();
        }
        const string live = "okpjellyfin://live/Jellyfin.mkv";
        var queue = _player.Queue!;
        queue.QueueInsert(queue.Current!, [live], QueueInsertMode.Append);
        string row = queue.Current!;
        Assert.Equal(!authorized, _return.Waits(row));
        var parked = new ParkedLane(MediaLane.Video, row, queue) { Position = Left };
        lanes.PutBack(parked);
        (_player.Parked, _player.ParkedQueue) = (parked, queue);
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        if (!authorized)
            await _app.SignInAsync();
        await SettledAsync();

        await _app.Service.SignOutAsync();

        Assert.Same(parked, lanes.Parked);
        Assert.Equal(_film, parked.Source);
        Assert.Equal(Left, parked.Position);
        Assert.True(_return.Waits(parked.Source));
        Assert.Equal([File, _film, _later], queue.Items);
        Assert.Equal(Song, _player.Shown);

        await _app.SignInAsync();
        await SettledAsync();
        int loads = _player.Loads.Count;
        (_player.Parked, _player.ParkedQueue) = (null, null);
        (_player.Queue, _player.Shown, _player.Active) = (queue, parked.Source, false);
        _return.Returned(parked.Source, parked.Position!.Value);
        await SettledAsync();
        var load = Assert.Single(_player.Loads.Skip(loads));
        Assert.Equal((Left, true), (load.Start, load.Paused));
        Assert.False(_return.Waits(queue.Current));
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public Task Sign_out_keeps_local_entries_in_a_put_away_queue(bool jellyfinFirst) => Ui.RunAsync(async () =>
    {
        var lanes = new MediaLanes();
        _app.Service.SignedOut += () => Resume.JellyfinSignedOut(
            lanes, path => _titles.TitleOf(path) ?? path, _history.IsFromPrivate, _return.KeepsOnSignOut);
        await _app.SignInAsync();
        const string stream = "okpjellyfin://live/Jellyfin.mkv";
        string[] rows = jellyfinFirst ? [stream, Song] : [Song, stream];
        var queue = new Playlist(rows, rows[0], sort: false);
        Resume.Hold(new ParkedLane(MediaLane.Video, rows[0], queue) { Position = Left });

        await _app.Service.SignOutAsync();

        var away = Assert.IsType<ParkedLane>(Resume.PutAway);
        Assert.Equal(Song, away.Source);
        Assert.Equal(Song, Assert.Single(away.Queue!.Items));
        Assert.Equal(jellyfinFirst ? (double?)null : Left, away.Position);
    });

    private const string SignOutMovie = "okpjellyfin://movie/Jellyfin.mkv";
    private const string SignOutSong = "okpjellyfin://song/Music.audio";

    [Theory]
    [InlineData(false, false, SongName)]
    [InlineData(true, false, File)]
    [InlineData(true, true, SongName)]
    public Task Sign_out_leaves_the_next_local_entry_waiting(bool shuffle, bool wrap, string next) => Ui.RunAsync(async () =>
    {
        int[] order = !shuffle ? [] : wrap ? [2, 0, 1] : [1, 0, 2];
        var queue = Playlist.Restore([File, SignOutMovie, SongName], 1, order, wrap ? RepeatMode.All : RepeatMode.Off);
        await StartSignOutAsync(queue);

        await _app.Service.SignOutAsync();

        AssertWaitingAfterSignOut(queue, next);
        Assert.Equal(wrap ? RepeatMode.All : RepeatMode.Off, queue.Repeat);
        Assert.Equal(shuffle, queue.Shuffle);
        Assert.Equal(!shuffle ? [] : wrap ? new[] { 1, 0 } : new[] { 0, 1 }, queue.ShuffledOrder);
    });

    [Theory]
    [InlineData(SignOutMovie)]
    [InlineData(SignOutSong)]
    public Task Sign_out_closes_a_Jellyfin_only_queue(string stream) => Ui.RunAsync(async () =>
    {
        var queue = new Playlist([stream], stream);
        await StartSignOutAsync(queue);

        await _app.Service.SignOutAsync();

        Assert.Empty(queue.Items);
        Assert.Null(_player.Queue);
        Assert.Null(_player.Shown);
        Assert.False(_player.Active);
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public Task Sign_out_leaves_local_playback_alone(bool mixed) => Ui.RunAsync(async () =>
    {
        var queue = new Playlist(mixed ? [File, SignOutMovie, SongName] : [File, SongName], File, sort: false);
        await StartSignOutAsync(queue);

        await _app.Service.SignOutAsync();

        Assert.Same(queue, _player.Queue);
        Assert.Equal([File, SongName], queue.Items);
        Assert.Equal(File, queue.Current);
        Assert.Equal(File, _player.Shown);
        Assert.True(_player.Active);
        Assert.Equal(Left, _player.Place);
    });

    [Fact]
    public Task Sign_out_leaves_the_next_entry_waiting_while_logout_is_blocked() => Ui.RunAsync(async () =>
    {
        var queue = new Playlist([File, SignOutSong, SongName], SignOutSong, sort: false);
        await StartSignOutAsync(queue);
        var entered = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var release = new ManualResetEventSlim();
        Server["logout"] = _ =>
        {
            entered.SetResult();
            release.Wait(TimeSpan.FromSeconds(30));
            return "{}";
        };

        try
        {
            await _app.Service.SignOutAsync().WaitAsync(TimeSpan.FromSeconds(5));
            await entered.Task.WaitAsync(TimeSpan.FromSeconds(5));
            Assert.False(_app.Service.Retiring.IsCompleted);
            AssertWaitingAfterSignOut(queue, SongName);
        }
        finally
        {
            release.Set();
            await _app.Service.Retiring.WaitAsync(TimeSpan.FromSeconds(5));
        }
    });

    private const string SongName = "b.flac";

    private async Task StartSignOutAsync(Playlist queue)
    {
        var lanes = new MediaLanes();
        _app.Service.SignedOut += () => _return.SignedOut(
            lanes, path => _titles.TitleOf(path) ?? path, _history.IsFromPrivate, _player.ShowWaiting, _player.Closes);
        await _app.SignInAsync();
        (_player.Queue, _player.Shown, _player.Active, _player.Place) = (queue, queue.Current, true, Left);
    }

    private void AssertWaitingAfterSignOut(Playlist queue, string next)
    {
        Assert.Same(queue, _player.Queue);
        Assert.Equal([File, SongName], queue.Items);
        Assert.Equal(next, queue.Current);
        Assert.Equal(next, _player.Shown);
        Assert.False(_player.Active);
        Assert.Equal(0, _player.Place.GetValueOrDefault());
        Assert.Empty(_player.Loads);
        Assert.Empty(_player.WentOn);
    }

    [Fact]
    public Task The_queue_is_there_at_once_and_the_saved_sign_in_brings_the_film_back_paused() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        Server["restore"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return """{"user":"Ada"}""";
        };
        SaveSignIn();
        Start(); // does not wait for the server

        Assert.Equal((_film, Left, JellyfinQueueReturn.Connecting),
            (_return.Front!.Row, _return.Front.Position, _return.Front.Reason));
        Assert.Equal("Jellyfin title: needs its sign-in and server", _titles.TitleOf(_film));
        Assert.Empty(_player.Loads);

        release.Set();
        await SettledAsync();
        var load = Assert.Single(_player.Loads);
        Assert.Equal((Left, true), (load.Start, load.Paused));
        Assert.Equal([File, load.Stream], _player.Queue!.Items.Take(2));
        Assert.Equal(load.Stream, _player.Queue.Current);
        Assert.Equal("Film 1", _titles.TitleOf(load.Stream));
        Assert.Equal("Film 2", _titles.TitleOf(_player.Queue.Items[2]));
        Assert.Null(_return.Front);
        Assert.Equal(["restore", "visibility", "prepareplaylist", "captureplaylist", "activateplaylist"], Server.Actions);
        Assert.Empty(_player.Said);
        Assert.Equal((load.Stream, Left), (Quit()!.Value.Current, _core.Kept!.Value.Position)); // closed before it plays
    });

    [Fact]
    public Task Without_a_sign_in_it_says_so_stays_for_the_next_start_and_goes_on_after_one() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        Assert.Equal(JellyfinQueueReturn.SignIn, _return.Front!.Reason);

        _player.Choice++;
        _return.Open(_film); // a click on the row or Retry
        await SettledAsync();
        Assert.Contains(JellyfinQueueReturn.SignIn, _player.Said);
        Assert.Empty(_player.Loads);

        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
    });

    [Fact]
    public Task A_title_nobody_signed_in_for_is_kept_again_with_its_place() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        Resume.Cancel(); // something was chosen that then did not open
        var kept = Quit()!.Value;
        Assert.Equal((_film, Left), (kept.Current, kept.Position));
        Assert.Equal([File, _film, _later], kept.Items);

        await _app.SignInAsync(); // the player is closed
        await SettledAsync();
        Assert.Empty(_player.Loads);
    });

    [Fact]
    public Task Another_account_neither_opens_nor_loses_the_film() => Ui.RunAsync(async () =>
    {
        _profile = Theirs;
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Equal(JellyfinQueueReturn.OtherAccount, _return.Front!.Reason);
        Assert.Empty(_player.Loads);
        Assert.Empty(Server.Requests("prepareplaylist"));

        await _app.Service.SignOutAsync();
        Assert.Equal(JellyfinQueueReturn.SignIn, _return.Front!.Reason);
        _profile = Mine;
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal(Left, _player.Loads.Single().Start);
    });

    [Fact]
    public Task A_server_that_is_away_is_asked_again_by_retry() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        Server["restore"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        Start();
        await SettledAsync();
        Assert.StartsWith("Could not reach Jellyfin.", _return.Front!.Reason);
        Assert.Contains("Your place is kept", _return.Front.Reason);

        Server["restore"] = _ => """{"user":"Ada"}""";
        _player.Choice++;
        _return.Open(_film);
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
        Assert.All(FakeJellyfin.Secrets,
            secret => Assert.DoesNotContain(secret, string.Join(' ', _player.Said.Concat(_app.Log))));
    });

    /// <summary>The account is there, but it has no policy yet (#1673).</summary>
    [Fact]
    public Task A_title_waits_for_a_server_that_does_not_answer_for_the_policy() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        _canPlay = false; // so that it still waits when the account is there
        Start();
        await SettledAsync();
        Assert.Equal("Ada", _app.Service.User);
        _canPlay = true;
        var works = Server["visibility"];
        Server["visibility"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        await SettledAsync();
        Assert.StartsWith("Could not reach Jellyfin.", _return.Front!.Reason);
        Assert.Contains("Your place is kept", _return.Front.Reason);
        Assert.Empty(Server.Requests("prepareplaylist"));

        Server["visibility"] = works;
        _player.Choice++;
        _return.Open(_film);
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
    });

    [Fact]
    public Task Nothing_is_asked_for_when_the_player_cannot_play_it() => Ui.RunAsync(async () =>
    {
        _canPlay = false;
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Equal(JellyfinBrowser.PlaybackUnavailable, _return.Front!.Reason);
        Assert.Empty(Server.Requests("prepareplaylist"));
    });

    [Fact]
    public Task A_title_the_server_does_not_offer_keeps_its_place() => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1));
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Equal((JellyfinQueueReturn.Gone, Left), (_return.Front!.Reason, _return.Front.Position));
        Assert.Equal(_player.Shown, _player.Queue!.Current);
        Assert.Equal("Jellyfin item unavailable", _titles.TitleOf(_player.Shown));
        Assert.Equal(Left, Quit()!.Value.Position);
    });

    [Fact]
    public Task One_title_the_account_may_not_see_does_not_keep_the_film_away() => Ui.RunAsync(async () =>
    {
        _refused.Add(Item(2));
        await StartedAsync();
        Assert.Equal([2, 1], Server.Requests("prepareplaylist").Select(request => request.GetProperty("sources").GetArrayLength()));
        Assert.Equal(_later, _player.Queue!.Items[2]); // it still waits
        Assert.True(_return.Waits(_later));
    });

    // ---- something else is opened ----

    /// <summary>The server has the question and answers when the test releases it.</summary>
    private async Task AskedAsync(ManualResetEventSlim release)
    {
        using var asked = new ManualResetEventSlim();
        Server["prepareplaylist"] = _ =>
        {
            asked.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"playlistBatch":"{{Guid.NewGuid()}}","playlistStreams":["okpjellyfin://l1/Jellyfin.mkv","okpjellyfin://l2/Jellyfin.mkv"]}""";
        };
        SaveSignIn();
        Start();
        Assert.True(await Task.Run(() => asked.Wait(TimeSpan.FromSeconds(30))));
    }

    [Fact]
    public Task A_late_answer_replaces_nothing_that_was_opened_meanwhile() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        await AskedAsync(release);
        _player.Opens(File, new Playlist([File], File, sort: false));
        release.Set();
        await SettledAsync();

        Assert.Empty(_player.Loads);
        Assert.Equal(File, _player.Shown);
        Assert.Equal([File], _player.Queue!.Items);
        Assert.Empty(Server.Requests("activateplaylist")); // it would end a saved playlist that plays now
        Assert.Null(_return.Front);
    });

    [Fact]
    public Task Another_entry_of_the_queue_plays_on_and_the_film_keeps_its_place() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        await AskedAsync(release);
        _player.Opens(File, _player.Queue!);
        release.Set();
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Equal(File, _player.Shown);

        const string film = "okpjellyfin://l1/Jellyfin.mkv";
        Assert.True(_return.Knows(film));
        _player.Choice++;
        _return.Open(film);
        Assert.Equal((film, Left, false), _player.Loads.Single());
        // The place counts once. After that it is an entry like any other.
        Assert.Equal(0, (await _titles.ReopenAsync(film, () => _player.Queue)).Playback!.Start);
    });

    [Fact]
    public Task A_film_chosen_while_it_is_looked_for_does_not_start_over_a_later_choice() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        await AskedAsync(release);
        _player.Choice++; // a song is being looked for
        release.Set();
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Equal((JellyfinQueueReturn.Ready, Left), (_return.Front!.Reason, _return.Front.Position)); // Retry opens it
        Assert.Equal(_player.Shown, _player.Queue!.Current);
    });

    [Fact]
    public Task A_click_on_another_waiting_title_plays_that_one() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        SaveSignIn();
        _player.Choice++;
        _return.Open(_later);
        await SettledAsync();
        var load = Assert.Single(_player.Loads);
        Assert.Equal((_player.Queue!.Items[2], 0.0, false), load);
    });

    [Fact]
    public Task Another_title_is_not_fetched_over_a_film_the_viewer_stays_with() => Ui.RunAsync(async () =>
    {
        _refused.Add(Item(2));
        await StartedAsync();
        string film = _player.Shown!;
        using var release = new ManualResetEventSlim();
        using var asked = new ManualResetEventSlim();
        Server["prepareplaylist"] = _ =>
        {
            asked.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return $$"""{"playlistBatch":"{{Guid.NewGuid()}}","playlistStreams":["okpjellyfin://l2/Jellyfin.mkv"]}""";
        };
        _player.Choice++;
        _return.Open(_later);
        Assert.True(await Task.Run(() => asked.Wait(TimeSpan.FromSeconds(30))));
        _player.Choice++;
        release.Set();
        await SettledAsync();

        Assert.Single(Server.Requests("activateplaylist")); // another one would take the film's location away
        Assert.True(_app.Service.OpensAgain(film));
        Assert.Equal(film, _player.Shown);
    });

    [Fact]
    public Task A_late_sign_in_does_not_replace_what_the_viewer_has_chosen_and_still_opens() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        _player.Choice++; // a saved playlist, or a song on a drive that sleeps
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Empty(Server.Requests("prepareplaylist")); // a playlist of the same account may be on its way
        Assert.Equal((_film, Left, JellyfinQueueReturn.Ready),
            (_return.Front!.Row, _return.Front.Position, _return.Front.Reason));

        _player.Choice++;
        _return.Open(_film); // Retry
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
    });

    [Fact]
    public Task A_refused_title_is_not_asked_for_again_over_a_later_choice() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        using var asked = new ManualResetEventSlim();
        Server["prepareplaylist"] = _ =>
        {
            asked.Set();
            release.Wait(TimeSpan.FromSeconds(30));
            return FakeJellyfin.Error("Jellyfin refused this title.");
        };
        SaveSignIn();
        Start();
        Assert.True(await Task.Run(() => asked.Wait(TimeSpan.FromSeconds(30))));
        _player.Choice++;
        release.Set();
        await SettledAsync();
        Assert.Single(Server.Requests("prepareplaylist"));
        Assert.Equal(JellyfinQueueReturn.Ready, _return.Front!.Reason);
    });

    [Fact]
    public Task A_film_keeps_its_place_when_another_file_opens_over_it() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string film = _player.Shown!;
        _return.Plays(500, 7200);
        _player.Opens(File, _player.Queue!);
        _return.Plays(30, 90); // of the file
        _player.Choice++;
        _return.Open(film);
        Assert.Equal((film, 500.0, false), _player.Loads[^1]);
    });

    [Fact]
    public Task A_later_title_that_breaks_off_can_be_retried_and_is_kept() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string film = _player.Shown!, next = _player.Queue!.Items[2];
        Assert.True(_return.Knows(next));
        _return.Open(next, keepPage: true); // the queue goes on
        Assert.Equal((next, 0.0, false), _player.Loads[^1]);
        _player.Active = false; // it did not even begin
        Assert.Equal((next, 0.0), (_return.Front!.Row, _return.Front.Position));

        _player.Active = true;
        _return.Plays(300, 7200);
        _player.Active = false;
        Assert.Equal((next, 300.0, JellyfinQueueReturn.Ready),
            (_return.Front!.Row, _return.Front.Position, _return.Front.Reason));
        _player.Choice++;
        _return.Open(film); // the one before is where it was left
        Assert.Equal((film, Left), (_player.Loads[^1].Stream, _player.Loads[^1].Start));
        _return.Open(next);
        _player.Active = false;
        var kept = Quit()!.Value;
        Assert.Equal((next, 300.0), (kept.Current, kept.Position));
    });

    // ---- a sign-in that is on its way ----

    /// <summary>The saved sign-in is being used until the test releases it.</summary>
    private void StartSigningIn(ManualResetEventSlim release, string answer)
    {
        Server["restore"] = _ =>
        {
            release.Wait(TimeSpan.FromSeconds(30));
            return answer;
        };
        SaveSignIn();
        Start();
    }

    [Fact]
    public Task A_title_chosen_during_the_sign_in_plays_after_it() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        StartSigningIn(release, """{"user":"Ada"}""");
        _player.Choice++;
        _return.Open(_later);
        await Task.Delay(50); // long enough for a wrong answer
        Assert.Equal(JellyfinQueueReturn.Connecting, _return.Front!.Reason);
        release.Set();
        await SettledAsync();
        Assert.Equal((_player.Queue!.Items[2], 0.0, false), Assert.Single(_player.Loads));
        Assert.Single(Server.Requests("restore"));
    });

    [Fact]
    public Task Why_the_sign_in_failed_reaches_whoever_asked_meanwhile() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        StartSigningIn(release, FakeJellyfin.Error("Could not reach Jellyfin."));
        _player.Choice++;
        _return.Open(_film);
        release.Set();
        await SettledAsync();
        Assert.StartsWith("Could not reach Jellyfin.", _return.Front!.Reason);
        Assert.Contains(_player.Said, said => said.StartsWith("Could not reach Jellyfin.", StringComparison.Ordinal));
    });

    // ---- a song over the film ----

    [Fact]
    public Task A_film_under_a_song_outlives_a_quit_in_a_private_session() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var parked = new ParkedLane(MediaLane.Video, _film, _player.Queue) { Position = Left };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Assert.True(_core.OnDisk);
        _app.Private = true;
        _return.PrivateChanged(true);
        Quit(parked, isPrivate: true);
        Assert.True(_core.OnDisk);
    });

    [Theory]
    [InlineData(false)] // a song that was not found, and then a video
    [InlineData(true)]  // a video over the song
    public Task A_film_that_something_replaced_does_not_stay_on_disk(bool parked) => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var lane = new ParkedLane(MediaLane.Video, _film, _player.Queue) { Position = Left };
        _return.Leave(parks: true);
        if (parked)
        {
            _player.ParkedQueue = _player.Queue;
            _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        }
        _player.Opens(File, new Playlist([File], File, sort: false));
        if (parked)
            _return.Replaced(lane);
        Assert.False(_core.OnDisk);
    });

    [Theory]
    [InlineData(File, false)]
    [InlineData("/films/other.mkv", true)]
    public Task A_parked_queue_that_holds_what_left_History_goes(string removed, bool stays) => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var parked = new ParkedLane(MediaLane.Video, _film, _player.Queue) { Position = Left };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        _return.HistoryRemoved([removed], parked);
        Assert.Equal(stays, _core.OnDisk);
    });

    [Fact]
    public Task A_film_that_still_waits_under_a_song_is_the_one_that_is_kept() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var front = _return.Front!;
        var parked = new ParkedLane(MediaLane.Video, front.Row, _player.Queue) { Position = front.Position };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Assert.True(_return.Waits(parked.Source));

        // It comes back, and is parked again.
        (_player.Queue, _player.ParkedQueue, _player.Shown, _player.Active) = (parked.Queue, null, parked.Source, false);
        _return.Returned(parked.Source, parked.Position!.Value);
        await SettledAsync();
        Assert.Equal((_film, Left), (_return.Front!.Row, _return.Front.Position));
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);

        var kept = Quit(parked)!.Value;
        Assert.Equal((_film, Left), (kept.Current, kept.Position));
    });

    [Fact]
    public Task A_title_the_server_does_not_offer_is_kept_under_a_song_too() => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1));
        SaveSignIn();
        Start();
        await SettledAsync();
        string film = _player.Shown!;
        var parked = new ParkedLane(MediaLane.Video, film, _player.Queue) { Position = Left };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        var kept = Quit(parked)!.Value;
        Assert.Equal((film, Left), (kept.Current, kept.Position));
    });

    [Fact]
    public Task A_parked_film_the_viewer_removed_from_History_is_not_kept() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var parked = new ParkedLane(MediaLane.Video, _film, _player.Queue) { Position = Left, Withheld = true };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Assert.Equal(Song, Quit(parked)!.Value.Current);
    });

    // ---- the account, the policy and the private session ----

    [Fact]
    public Task A_private_session_starts_nothing_and_the_film_waits_until_it_ends() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        _app.Private = true;
        _return.PrivateChanged(true);
        Assert.Equal(JellyfinQueueReturn.PrivateSession, _return.Front!.Reason);
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal(JellyfinQueueReturn.PrivateSession, _return.Front!.Reason);
        Assert.Empty(_player.Loads);
        Assert.Empty(Server.Requests("prepareplaylist"));

        _app.Private = false;
        _return.PrivateChanged(false);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        Assert.Equal((Left, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
        Assert.False(Resume.Withheld);
    });

    [Fact]
    public Task The_saved_sign_in_is_used_once_the_private_session_is_over() => Ui.RunAsync(async () =>
    {
        _app.Private = true;
        SaveSignIn();
        Start();
        _return.PrivateChanged(true);
        await SettledAsync();
        Assert.Equal(0, _app.Store.Loads);

        _app.Private = false;
        _return.PrivateChanged(false);
        await SettledAsync();
        Assert.Equal(Left, _player.Loads.Single().Start);
    });

    [Theory]
    [InlineData(false, false)]
    [InlineData(true, false)]
    [InlineData(false, true)]
    public Task A_film_that_only_waited_in_a_private_session_is_kept_without_what_was_added_in_it(
        bool changed, bool cleared) => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        _return.PrivateChanged(true);
        if (changed)
            _player.Queue!.QueueInsert(_film, ["/films/private.mkv"], QueueInsertMode.Append);
        if (cleared)
            Resume.HistoryCleared();
        _return.PrivateChanged(false);
        Assert.Equal([File, _film, _later], _player.Queue!.Items);
        Assert.Equal(cleared, Quit() is null);
    });

    [Fact]
    public Task A_title_the_server_does_not_offer_is_kept_over_a_private_session() => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1));
        SaveSignIn();
        Start();
        await SettledAsync();
        foreach (bool isPrivate in new[] { true, false })
        {
            _app.Private = isPrivate;
            _return.PrivateChanged(isPrivate);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
        }
        Assert.False(Resume.Withheld);
        Assert.Equal(JellyfinQueueReturn.Gone, _return.Front!.Reason);
        Assert.Equal(Left, Quit()!.Value.Position);
    });

    [Fact]
    public Task A_film_that_came_back_from_under_a_song_loads_again_after_a_new_policy() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        _player.Choice += 2; // the song, and the way back
        _return.InFront();
        await _app.Service.RefreshAsync();
        await SettledAsync();
        Assert.Equal((2, true), (_player.Loads.Count, _player.Loads[^1].Paused));
    });

    [Fact]
    public Task A_new_policy_makes_the_open_film_wait_at_its_present_place() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string before = _player.Shown!;
        _player.Place = 500; // it plays
        _return.Plays(500, 7200);

        _app.Private = true;
        _return.PrivateChanged(true);
        Assert.False(_player.Active); // whatever the server is doing
        _player.Place = 900;
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        Assert.Equal((_film, 500.0, JellyfinQueueReturn.PrivateSession),
            (_return.Front!.Row, _return.Front.Position, _return.Front.Reason));
        Assert.False(_player.Active);
        Assert.Equal([File, _film, _later], _player.Queue!.Items);

        _app.Private = false;
        _return.PrivateChanged(false);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        var load = _player.Loads[^1];
        Assert.NotEqual(before, load.Stream);
        Assert.Equal((500.0, true), (load.Start, load.Paused));
        Assert.False(Resume.Withheld); // nothing of it was seen in the private session
    });

    [Fact]
    public Task Signing_out_makes_the_film_wait_and_it_is_kept() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        _player.Place = 500;
        await _app.Service.SignOutAsync();
        await SettledAsync();
        Assert.Equal((_film, 500.0, JellyfinQueueReturn.SignIn),
            (_return.Front!.Row, _return.Front.Position, _return.Front.Reason));
        var kept = Quit()!.Value;
        Assert.Equal((_film, 500.0), (kept.Current, kept.Position));
    });

    [Fact]
    public Task A_policy_that_names_the_account_differently_still_opens_its_titles() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        Start(index: 0); // the file plays, and the films are next
        await SettledAsync();
        Assert.DoesNotContain(_film, _player.Queue!.Items);
        _profile = Theirs;
        await _app.Service.RefreshAsync(); // nothing here says that the queue is in use
        await SettledAsync();
        Assert.DoesNotContain(_film, _player.Queue.Items);
        Assert.Equal(2, Server.Requests("prepareplaylist").Count);

        await _app.Service.SignOutAsync(); // the next one may be somebody else
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Contains(_film, _player.Queue.Items);
        Assert.Empty(_player.Loads);
    });

    [Fact]
    public Task The_libraries_are_not_listed_again_while_the_queue_has_the_film() => Ui.RunAsync(async () =>
    {
        _app.Service.PlaylistInUse = () => _return.InUse;
        await StartedAsync();
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        (_player.ParkedQueue, _player.Queue) = (_player.Queue, null); // a song parked it
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        _player.ParkedQueue = null;
        await _app.Service.RefreshAsync();
    });

    [Fact]
    public Task Retry_after_a_source_broke_off_goes_on_from_there() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        _return.Plays(500, 7200);
        _player.Active = false; // the engine gave up
        Assert.Equal((500.0, JellyfinQueueReturn.Ready), (_return.Front!.Position, _return.Front.Reason));
        _player.Choice++;
        _return.Open(_player.Shown!);
        Assert.Equal((_player.Shown, 500.0, true), _player.Loads[^1]);

        _return.Plays(7199.5, 7200); // to its end
        _player.Active = false;
        Assert.Null(_return.Front);
    });

    // ---- History is cleared ----

    [Fact]
    public Task Up_Next_forgets_the_places_and_what_is_loaded_stays_where_it_is() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string film = _player.Shown!, next = _player.Queue!.Items[2];
        _return.Plays(500, 7200);
        _player.Choice++;
        _return.Open(next);
        _return.Plays(300, 7200);
        Assert.Equal([next], _return.HistoryCleared(null));

        _player.Active = false; // it breaks off
        Assert.Equal(300, _return.Front!.Position);
        _player.Choice++;
        _return.Open(film);
        Assert.Equal((film, 0.0), (_player.Loads[^1].Stream, _player.Loads[^1].Start));
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)] // it was under a song when the history was cleared
    public Task A_film_that_was_loaded_at_the_clearing_starts_over_from_Up_Next(bool parks) => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string film = _player.Shown!, next = _player.Queue!.Items[2];
        _return.Plays(500, 7200);
        if (parks)
        {
            var parked = new ParkedLane(MediaLane.Video, film, _player.Queue) { Position = 500 };
            _player.ParkedQueue = _player.Queue;
            _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
            Assert.Equal([film], _return.HistoryCleared(parked));
            _player.Opens(film, parked.Queue!); // the way back
            _player.ParkedQueue = null;
            _return.InFront(parked);
        }
        else
        {
            Assert.Equal([film], _return.HistoryCleared(null));
        }
        _return.Plays(510, 7200);
        _player.Active = false; // it breaks off, and Retry goes on
        _player.Choice++;
        _return.Open(film);
        Assert.Equal((film, 510.0, true), _player.Loads[^1]);

        _player.Choice++;
        _return.Open(next);
        _player.Choice++;
        _return.Open(film);
        Assert.Equal((film, 0.0, false), _player.Loads[^1]);
        _return.Plays(40, 7200); // from here on it is a film like any other
        _return.Open(next);
        _return.Open(film);
        Assert.Equal(40, _player.Loads[^1].Start);
    });

    [Fact]
    public Task A_title_that_waits_starts_over_after_the_history_was_cleared() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        Resume.HistoryCleared();
        Assert.Empty(_return.HistoryCleared(null)); // nothing of it was seen
        Assert.Equal((_film, 0.0), (_return.Front!.Row, _return.Front.Position));
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal((0.0, true), (_player.Loads.Single().Start, _player.Loads.Single().Paused));
    });

    [Fact]
    public Task A_parked_title_starts_over_only_when_it_waited() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var parked = Park();
        Assert.Empty(_return.HistoryCleared(parked));
        Assert.Equal(0, _return.PlaceOf(parked));

        const string film = "okpjellyfin://seen/Jellyfin.mkv";
        var seen = new ParkedLane(MediaLane.Video, film, null) { Position = 500 };
        Assert.Equal([film], _return.HistoryCleared(seen));
        Assert.Equal(500, _return.PlaceOf(seen));
    });

    // ---- its card in "Continue on Jellyfin" ----

    private static JellyfinVideo Card(int item) => new(Item(item).Replace("-", ""), "Film", "Movie"); // as the server names it

    [Fact]
    public Task The_card_of_the_film_on_Home_leads_to_it_and_not_to_a_new_queue() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        _player.Choice++; // so that it does not load by itself
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal((JellyfinCardClick.Retry, JellyfinCardClick.Open), (_return.ClickOn(Card(1), null), _return.ClickOn(Card(9), null)));

        _player.Choice++;
        _return.Open(_return.Front!.Row);
        await SettledAsync();
        Assert.Equal(JellyfinCardClick.Show, _return.ClickOn(Card(1), null));

        var parked = new ParkedLane(MediaLane.Video, _player.Shown!, _player.Queue) { Position = 500 };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Assert.Equal(JellyfinCardClick.BringBack, _return.ClickOn(Card(1), parked));
        await _app.Service.SignOutAsync(); // it waits again
        Assert.True(_return.Waits(parked.Source));
        Assert.Equal(JellyfinCardClick.BringBack, _return.ClickOn(Card(1), parked));
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public Task The_card_opens_the_film_anew_when_the_server_does_not_offer_the_entry(bool parks) => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1)); // its edition; the film is offered in another one
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Equal(JellyfinQueueReturn.Gone, _return.Front!.Reason);
        Assert.Equal(JellyfinCardClick.Open, _return.ClickOn(Card(1), parks ? Park() : null));
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public Task The_card_opens_the_film_for_another_account(bool parks) => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        await _app.Service.SignOutAsync();
        await SettledAsync();
        Assert.Equal(JellyfinCardClick.Retry, _return.ClickOn(Card(1), null)); // nobody is there to open it anew
        _profile = Theirs;
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal(JellyfinQueueReturn.OtherAccount, _return.Front!.Reason);
        Assert.Equal(JellyfinCardClick.Open, _return.ClickOn(Card(1), parks ? Park() : null));
    });

    [Fact]
    public Task The_card_of_a_film_that_Retry_opened_keeps_its_queue() => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1));
        SaveSignIn();
        Start();
        await SettledAsync();
        string film = _player.Shown!;
        _player.Choice++;
        _return.Open(film); // it is on the server again
        Assert.True(_player.Active);
        _return.Plays(500, 7200);
        Assert.False(_return.CannotOpen(film));

        _player.Active = false; // it breaks off
        Assert.Equal(JellyfinCardClick.Retry, _return.ClickOn(Card(1), null));
        _player.Active = true;
        var parked = new ParkedLane(MediaLane.Video, film, _player.Queue) { Position = 500 };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Assert.Equal(JellyfinCardClick.BringBack, _return.ClickOn(Card(1), parked));
    });

    /// <summary>A song starts over the title that waits in front.</summary>
    private ParkedLane Park()
    {
        var front = _return.Front!;
        var parked = new ParkedLane(MediaLane.Video, front.Row, _player.Queue) { Position = front.Position, NotOpened = true };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        return parked;
    }

    // ---- the queue moves on by itself ----

    [Fact]
    public Task The_queue_asks_for_a_title_that_only_waits_when_the_film_ends() => Ui.RunAsync(async () =>
    {
        string third = _core.Row(Mine, 3);
        _refused.Add(Item(3));
        SaveSignIn();
        var queue = _core.Take([_film, _later, third], 0, Left);
        (_player.Queue, _player.Shown) = (queue.Playlist, queue.Playlist.Current);
        _return.CameBack(queue);
        await SettledAsync();
        Assert.True(_return.Waits(_later)); // the third one had them all refused

        string? next = _player.Queue!.AutoAdvanceOver(_return.CannotOpen);
        Assert.Equal(_later, next);
        _player.Choice++;
        _return.Open(next!, keepPage: true);
        await SettledAsync();
        Assert.Equal("Film 1", _titles.TitleOf(_player.Shown));
        Assert.Equal((0.0, false), (_player.Loads[^1].Start, _player.Loads[^1].Paused));
        Assert.Equal(_player.Queue.Items[1], _player.Shown);

        _player.Choice++;
        _return.Open(third, keepPage: true);
        await SettledAsync();
        Assert.True(_return.CannotOpen(third)); // it was refused by itself
        Assert.Null(_player.Queue.AutoAdvanceOver(_return.CannotOpen));
    });

    [Theory]
    [InlineData(false, false)] // the server refuses it
    [InlineData(true, false)]  // or does not offer it
    [InlineData(false, true)]
    [InlineData(true, true)]
    public Task The_queue_goes_on_when_the_next_title_turns_out_to_be_gone(bool gone, bool chosen) => Ui.RunAsync(async () =>
    {
        const string last = "/films/last.mkv";
        var queue = _core.Take([File, _film, last], 0, 0);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, File, true);
        _return.CameBack(queue);
        await SettledAsync();
        _player.Choice++; // so that nothing is asked for by itself
        await _app.SignInAsync();
        await SettledAsync();
        (gone ? _gone : _refused).Add(Item(1));
        Assert.Equal(_film, _player.Queue!.AutoAdvanceOver(_return.CannotOpen));

        _player.Choice++;
        _return.Open(_film, keepPage: true, automatic: !chosen);
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Equal(chosen ? [] : new[] { last }, _player.WentOn); // the viewer is told instead
        Assert.Equal(last, _player.Queue.AutoAdvanceOver(_return.CannotOpen));
    });

    [Fact]
    public Task A_server_that_was_away_at_the_start_is_asked_again_when_the_file_ends() => Ui.RunAsync(async () =>
    {
        const string last = "/films/last.mkv";
        SaveSignIn();
        Server["restore"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        var queue = _core.Take([File, _film, _later, last], 0, 0);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, File, true);
        _return.CameBack(queue);
        await SettledAsync();
        Assert.Equal(_film, _player.Queue!.AutoAdvanceOver(_return.CannotOpen));

        _player.Choice++;
        _return.Open(_film, keepPage: true, automatic: true); // it is still away
        await SettledAsync();
        Assert.Equal([last], _player.WentOn);

        Server["restore"] = _ => """{"user":"Ada"}""";
        Assert.Equal(_film, _player.Queue.AutoAdvanceOver(_return.CannotOpen));
        _player.Choice++;
        _return.Open(_film, keepPage: true, automatic: true);
        await SettledAsync();
        Assert.Single(_player.Loads);
    });

    /// <summary>The same when the account is there and the server was away for its policy (#1673).</summary>
    [Fact]
    public Task A_server_that_was_away_for_the_policy_is_asked_again_when_the_file_ends() => Ui.RunAsync(async () =>
    {
        const string last = "/films/last.mkv";
        SaveSignIn();
        var queue = _core.Take([File, _film, _later, last], 0, 0);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, File, true);
        _return.CameBack(queue);
        await _app.Service.RestoreAsync();
        await SettledAsync();
        var works = Server["visibility"];
        Server["visibility"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        await Assert.ThrowsAsync<JellyfinException>(_app.Service.RefreshAsync);
        await SettledAsync();
        string next = _player.Queue!.AutoAdvanceOver(_return.CannotOpen)!;
        Assert.True(_return.Waits(next), "It goes over a title that nobody has asked for.");

        _player.Choice++;
        _return.Open(next, keepPage: true, automatic: true); // it is still away
        await SettledAsync();
        Assert.Equal([last], _player.WentOn);

        Server["visibility"] = works;
        next = _player.Queue.AutoAdvanceOver(_return.CannotOpen)!;
        Assert.True(_return.Waits(next));
        _player.Choice++;
        _return.Open(next, keepPage: true, automatic: true);
        await SettledAsync();
        Assert.Single(_player.Loads);
    });

    /// <summary>The server stays away while the private session begins and ends (#1673).</summary>
    [Fact]
    public Task A_title_that_waits_does_not_speak_of_a_private_session_that_is_over() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        _canPlay = false; // so that it still waits when the account is there
        Start();
        await SettledAsync();
        _canPlay = true;
        Server["visibility"] = _ => FakeJellyfin.Error("Could not reach Jellyfin.");
        foreach (bool on in new[] { true, false })
        {
            _app.Private = on;
            _return.PrivateChanged(on);
            await Assert.ThrowsAsync<JellyfinException>(_app.Service.PrivateChangedAsync);
            await SettledAsync();
        }
        Assert.StartsWith("Could not reach Jellyfin.", _return.Front!.Reason);
    });

    [Fact]
    public Task A_title_that_failed_once_is_asked_for_again_when_the_next_file_ends() => Ui.RunAsync(async () =>
    {
        const string last = "/films/last.mkv";
        _away = true; // for a moment
        SaveSignIn();
        var queue = _core.Take([File, _film, last], 0, 0);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, File, true);
        _return.CameBack(queue);
        await SettledAsync();
        Assert.Equal(_film, _player.Queue!.AutoAdvanceOver(_return.CannotOpen));

        _return.Open(_film, keepPage: true, automatic: true);
        await SettledAsync();
        Assert.Equal([last], _player.WentOn);
        _away = false;
        _player.Opens(last, _player.Queue);
        _player.Opens(File, _player.Queue);
        Assert.Equal(_film, _player.Queue.AutoAdvanceOver(_return.CannotOpen));
    });

    [Fact]
    public Task The_queue_goes_over_a_refused_title_and_one_of_another_account() => Ui.RunAsync(async () =>
    {
        const string last = "/films/last.mkv";
        _refused.Add(Item(1));
        SaveSignIn();
        var queue = _core.Take([File, _film, _core.Row(Theirs, 7), last], 0, 0);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, File, true);
        _return.CameBack(queue);
        await SettledAsync();
        _return.Open(_film, keepPage: true, automatic: true);
        await SettledAsync();
        Assert.Equal([last], _player.WentOn);
    });

    [Fact]
    public Task The_queue_goes_over_what_nobody_can_open_now() => Ui.RunAsync(async () =>
    {
        Start(index: 0);
        await SettledAsync();
        Assert.True(_return.CannotOpen(_later)); // signed out
        Assert.False(_return.CannotOpen(File));
        _player.Choice++; // so that nothing is asked for by itself
        await _app.SignInAsync();
        await SettledAsync();
        Assert.True(_return.Waits(_later));
        Assert.False(_return.CannotOpen(_later));
        _canPlay = false;
        Assert.True(_return.CannotOpen(_later));
        _canPlay = true;
        _app.Private = true;
        Assert.True(_return.CannotOpen(_later));
        _app.Private = false;
        await _app.Service.SignOutAsync();
        _profile = Theirs;
        await _app.SignInAsync();
        await SettledAsync();
        Assert.True(_return.CannotOpen(_later)); // of another account
    });

    [Fact]
    public Task The_card_of_a_film_that_was_parked_before_the_sign_in_brings_it_back() => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        var parked = new ParkedLane(MediaLane.Video, _film, _player.Queue) { Position = Left, NotOpened = true };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Equal(JellyfinCardClick.BringBack, _return.ClickOn(Card(1), parked));
    });

    // ---- what is kept ----

    [Fact]
    public Task Closing_while_a_title_the_server_did_not_offer_is_tried_again_keeps_it() => Ui.RunAsync(async () =>
    {
        _gone.Add(Item(1));
        SaveSignIn();
        Start();
        await SettledAsync();
        string film = _player.Shown!;
        _player.Choice++;
        _return.Open(film); // Retry
        Assert.True(_player.Active);
        _player.Place = null; // the engine knows nothing of it yet
        Resume.Cancel();
        var kept = Quit()!.Value;
        Assert.Equal((film, Left), (kept.Current, kept.Position));
    });

    [Theory]
    [InlineData(false)] // a folder without media, a drive that is away, a playlist that cannot be read
    [InlineData(true)]  // an album of the Jellyfin window
    public Task A_choice_leaves_the_queue_that_waits_on_disk(bool song) => Ui.RunAsync(async () =>
    {
        Start();
        await SettledAsync();
        _return.Choosing();
        _player.Choice++;
        Assert.Equal((_film, Left), (_return.Front!.Row, _return.Front.Position));
        if (song)
            _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        Quit(isPrivate: true);
        Assert.True(_core.OnDisk);

        _player.Opens(File, new Playlist([File], File, sort: false)); // now something else is there
        if (!song)
            Assert.False(_core.OnDisk);
    });

    [Fact]
    public void A_choice_wins_over_a_queue_that_is_still_being_read()
    {
        _core.Read([File, _film], 1, Left);
        Assert.True(Resume.Reading);
        _return.Choosing();
        Assert.False(Resume.Reading);
        Assert.Null(Resume.Take());
    }

    [Fact]
    public Task A_film_that_could_open_but_has_not_is_kept_under_a_song() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        await AskedAsync(release);
        _player.Choice++; // a song that is not found
        release.Set();
        await SettledAsync();
        var front = _return.Front!;
        Assert.Equal(JellyfinQueueReturn.Ready, front.Reason);
        var parked = new ParkedLane(MediaLane.Video, front.Row, _player.Queue) { Position = front.Position, NotOpened = true };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        var kept = Quit(parked)!.Value;
        Assert.Equal((front.Row, Left), (kept.Current, kept.Position));
    });

    [Fact]
    public Task A_film_that_opened_after_it_was_parked_does_not_come_back_once_it_was_closed() => Ui.RunAsync(async () =>
    {
        using var release = new ManualResetEventSlim();
        await AskedAsync(release);
        _player.Choice++; // a song that is not found
        release.Set();
        await SettledAsync();
        var parked = Park();
        Assert.True(_core.OnDisk);

        _player.Opens(parked.Source, parked.Queue!); // the way back to it
        _player.ParkedQueue = null;
        _return.InFront(parked);
        Assert.True(_core.OnDisk);
        _return.Leave(parks: false); // the viewer closes it
        Assert.False(_core.OnDisk);
    });

    [Theory]
    [InlineData(500.0, null, 500.0)]
    [InlineData(null, 300.0, 300.0)] // it had still to go to its place in History
    public Task An_album_of_the_server_cannot_be_kept_so_the_film_under_it_is(double? place, double? remembered, double kept) =>
        Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string film = _player.Shown!;
        var parked = new ParkedLane(MediaLane.Video, film, _player.Queue) { Position = place };
        _player.ParkedQueue = _player.Queue;
        const string album = "okpjellyfin://song/Music.audio";
        _player.Opens(album, new Playlist([album, Song], album, sort: false), parks: true);
        var front = _return.Close(parked, MediaLane.Music, autoAdvance: true, remembered)!;
        Resume.Quit(front, privateSession: false, resume: true, TimeSpan.FromSeconds(1));
        Assert.Equal((film, kept, MediaLane.Video), (_core.Kept!.Value.Current, _core.Kept.Value.Position, front.Lane));
    });

    [Fact]
    public Task Only_the_account_that_answers_by_itself_leaves_the_viewer_on_the_page() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        Assert.True(_player.KeptPage);
        _player.Active = false;
        _player.Choice++;
        _return.Open(_player.Shown!); // Retry
        Assert.False(_player.KeptPage);

        _player.ShowWaiting(_player.Shown!);
        await _app.Service.SignOutAsync();
        await SettledAsync();
        SaveSignIn();
        _player.Choice++;
        _return.Open(_return.Front!.Row);
        await SettledAsync();
        Assert.Equal((3, false), (_player.Loads.Count, _player.KeptPage));
    });

    [Fact]
    public Task Neither_a_film_that_opened_once_nor_a_title_that_waits_keeps_the_libraries_from_being_listed() => Ui.RunAsync(async () =>
    {
        _app.Service.PlaylistInUse = () => _return.InUse;
        await StartedAsync();
        const string once = "okpjellyfin://once/Jellyfin.mkv";
        _player.Opens(once, new Playlist([once, _core.Row(Theirs, 3)], once, sort: false));
        await _app.Service.RefreshAsync();
    });

    // ---- a YouTube video in front (#1313) ----

    private const string Page = "https://www.youtube.com/watch?v=SameVideo01";

    /// <summary>The next start after the player was closed in a video, with a file after it.</summary>
    private void StartInAVideo()
    {
        var queue = _core.Take([Page, File], 0, Left);
        Assert.True(queue is { Waits: true, WaitsForPlay: true });
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, Page, false);
        _return.CameBack(queue);
    }

    [Fact]
    public Task A_video_waits_for_Play_and_a_failure_keeps_its_queue_and_place() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        StartInAVideo();
        await SettledAsync();
        Assert.Empty(_player.Loads);
        Assert.Empty(Server.Actions); // no account is needed for it
        Assert.Equal(new WaitingTitle(Page, Left, "", IsPage: true), _return.Front);

        _player.Choice++;
        _return.Open(Page); // Play
        Assert.Equal((Page, Left, false), _player.Loads.Single());
        Assert.True(_core.OnDisk); // it may still fail
        _player.Active = false;
        _return.PageFailed(Page, "This video is private.");
        Assert.Equal(new WaitingTitle(Page, Left, "This video is private.", IsPage: true), _return.Front);
        Assert.Equal((Page, Left), (Quit()!.Value.Current, _core.Kept!.Value.Position));

        Assert.True(_return.PlaysPage(Page)); // its card on Home
        Assert.False(_return.PlaysPage("https://www.youtube.com/watch?v=OtherVid_-2"));
        _return.Plays(Left, 600);
        Assert.False(_return.IsPage(Page));
        Assert.False(_core.OnDisk);
        Assert.Equal([Page, File], _player.Queue!.Items);
    });

    [Theory]
    [InlineData(240, true, 240)]
    [InlineData(600, true, 0)]     // at its end
    [InlineData(240, false, Left)] // another video played in its place
    public void A_video_that_played_on_and_broke_off_returns_where_it_was(double last, bool keepsPlace, double kept)
    {
        StartInAVideo();
        _player.Choice++;
        _return.Open(Page);
        _return.Plays(Left, 600, keepsPlace);
        _return.Plays(last, 600, keepsPlace);
        _player.Active = false; // the engine gave up
        Assert.Null(_return.Front); // it does not wait for Jellyfin
        Assert.Equal((Page, kept), (Quit()!.Value.Current, _core.Kept!.Value.Position));
    }

    /// <summary>The viewer opens a video, which did not come back from the last start.</summary>
    private void OpenAVideo(params string[] queue) => _player.Opens(Page, new Playlist(queue, Page, sort: false));

    [Theory]
    [InlineData(90.0, 90)]
    [InlineData(null, 0)] // it has no place anywhere
    public void A_later_video_that_does_not_open_keeps_its_queue_and_place(double? startsAt, double kept)
    {
        OpenAVideo(File, Page, Song);
        _player.Active = false; // YouTube refused it
        var left = Quit(startsAt: startsAt)!.Value;
        Assert.Equal([File, Page, Song], left.Items);
        Assert.Equal((Page, kept), (left.Current, left.Position));

        OpenAVideo(Page); // alone
        _player.Active = false;
        Assert.Equal((Page, kept), (Quit(startsAt: startsAt)!.Value.Current, _core.Kept!.Value.Position));
    }

    [Fact]
    public void A_later_video_that_breaks_off_returns_where_it_was()
    {
        OpenAVideo(File, Page);
        _return.Plays(240, 600);
        _player.Active = false;
        Assert.Equal((Page, 240.0), (Quit(startsAt: 0)!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal(300, Quit(startsAt: 300, keptPlace: 300)!.Value.Position); // History holds on to a further one

        OpenAVideo(File, Page); // from its beginning, and it does not open
        _player.Active = false;
        Assert.Equal(0, Quit(startsAt: 0)!.Value.Position);
    }

    [Fact]
    public void A_file_that_fails_and_a_video_nobody_may_know_of_do_not_come_back()
    {
        _player.Opens(File, new Playlist([File, Page], File, sort: false));
        _player.Active = false;
        Assert.Null(Quit(startsAt: 90));

        OpenAVideo(File, Page);
        _player.Active = false;
        Assert.Null(Quit(isPrivate: true, startsAt: 90));
        _return.HistoryRemoved([Page], null);
        Assert.Null(Quit(startsAt: 90));
        Resume.QueueOpened(privateSession: false); // another queue, and History is cleared
        Assert.NotNull(Quit(startsAt: 90));
        Resume.HistoryCleared();
        _return.HistoryCleared(null);
        Assert.Null(Quit(startsAt: 90));
    }

    [Theory]
    [InlineData(true, 0)]
    [InlineData(false, 600)]
    public void A_video_that_ended_under_an_album_of_the_server_returns_at_its_beginning(bool ended, double kept)
    {
        var parked = new ParkedLane(MediaLane.Video, Page, new Playlist([Page, File], Page, sort: false)) { Position = 600, Ended = ended };
        const string album = "okpjellyfin://song/Music.audio";
        _player.Opens(album, new Playlist([album], album, sort: false), parks: true);
        Assert.Equal((Page, kept), (Quit(parked)!.Value.Current, _core.Kept!.Value.Position));
    }

    [Fact]
    public void A_video_that_waits_goes_when_something_else_opens()
    {
        StartInAVideo();
        _player.Opens(File, _player.Queue!);
        Assert.False(_core.OnDisk);
        Assert.False(_return.IsPage(Page));

        // Opened again like any other video, and it fails.
        (_player.Shown, _player.Active) = (Page, false);
        Assert.Null(_return.Front);
    }

    [Fact]
    public Task A_video_under_a_song_and_after_a_cleared_history_does_what_a_film_does() => Ui.RunAsync(async () =>
    {
        StartInAVideo();
        var parked = new ParkedLane(MediaLane.Video, Page, _player.Queue) { Position = Left, NotOpened = true };
        _player.ParkedQueue = _player.Queue;
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        _player.Opens("/music/next.flac", new Playlist(["/music/next.flac"], "/music/next.flac", sort: false)); // the album goes on
        Assert.True(_core.OnDisk);
        Assert.True(_return.IsPage(parked.Source));
        Assert.Equal((Page, Left), (Quit(parked)!.Value.Current, _core.Kept!.Value.Position));

        (_player.Queue, _player.ParkedQueue, _player.Shown, _player.Active) = (parked.Queue, null, Page, false);
        _return.Returned(Page, Left);
        await SettledAsync();
        Assert.Equal(Left, _return.Front!.Position);
        Resume.HistoryCleared();
        Assert.Empty(_return.HistoryCleared(null));
        Assert.Equal(0, _return.Front.Position);
        Assert.False(_core.OnDisk);
    });

    /// <summary>A song plays over the video that waits.</summary>
    private void PlayASong()
    {
        var parked = _player.Waiting(_return.Front!);
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        (_player.Parked, _player.ParkedQueue) = (parked, parked.Queue);
    }

    private void Private(bool on)
    {
        _app.Private = on;
        if (_player.Tracks is { } tracks)
            tracks.Private = on;
        _return.PrivateChanged(on);
    }

    private void OpenInPrivate()
    {
        _player.Opens("/films/private.mkv", new Playlist(["/films/private.mkv"], "/films/private.mkv", sort: false));
        Resume.QueueOpened(privateSession: true);
        _return.Plays(5, 600);
    }

    /// <summary>The account ends every location, and its titles wait until it gives them new ones.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task A_title_that_waited_for_its_account_is_as_private_as_it_was(bool isPrivate) => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        string before = _player.Shown!;
        _history.Opened(before, byViewer: true, fromPrivate: isPrivate);
        await _app.Service.SignOutAsync();
        Assert.Equal(_film, _return.Front!.Row);
        Assert.Equal(isPrivate, _history.IsFromPrivate(_film));
        await _app.SignInAsync();
        await SettledAsync();
        Assert.NotEqual(before, _player.Shown);
        Assert.Equal(isPrivate, _history.IsFromPrivate(_player.Shown!));
        Assert.False(_history.IsFromPrivate(_film));
        Assert.False(_history.IsFromPrivate(_player.Queue!.Items[2]));
    });

    /// <summary>The session closed it at once, and nothing of it was seen in there.</summary>
    [Fact]
    public Task A_film_that_a_private_session_put_away_comes_back_as_it_was() => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        _history.Opened(_player.Shown!, byViewer: true);
        _history.Private = true;
        Private(true);
        Assert.True(_history.IsFromPrivate(_film));
        _history.Private = false;
        Private(false);
        Assert.False(_history.IsFromPrivate(_film));
        Assert.False(Resume.Guest);
    });

    /// <summary>As on Linux: a queue that holds more than what was chosen may hold more of the session.</summary>
    [Theory]
    [InlineData(1, true)]
    [InlineData(2, false)]
    public void What_the_viewer_chooses_once_more_has_a_queue_like_any_other_when_it_is_alone(int entries, bool released)
    {
        string[] films = [.. new[] { "/films/private.mkv", "/films/next.mkv" }.Take(entries).Select(Path.GetFullPath)]; // as a playlist has them
        Private(true);
        _player.Opens(films[0], new Playlist(films, films[0], sort: false));
        Resume.QueueOpened(privateSession: true);
        Assert.False(_return.ChosenAnew(MediaLane.Video)); // not in the session
        Private(false);
        Assert.Equal((true, true), (Resume.Withheld, Resume.Guest));
        Assert.Equal(released, _return.ChosenAnew(MediaLane.Video));
        Assert.Equal((!released, !released), (Resume.Withheld, Resume.Guest));
        Assert.Equal(!released, Resume.OpensFromPrivate(inQueue: true));
        Assert.Equal(released, Quit() is { } kept && kept.Items.SequenceEqual(films));
    }

    /// <summary>Opening the file would list the same folder again. It may still be being listed.</summary>
    [Theory]
    [InlineData("folder", true)]
    [InlineData("listing", true)]
    [InlineData("added to", false)] // in the session, perhaps
    [InlineData("added what is there", true)]
    [InlineData("next is what is there", true)]
    public void A_queue_of_the_folder_is_like_any_other_once_its_file_is_chosen_again(string queue, bool released)
    {
        string[] films = [.. new[] { "/films/one.mkv", "/films/two.mkv" }.Select(Path.GetFullPath)];
        var folder = new Playlist(films, films[0]) { OfFolder = true };
        if (queue == "added to")
            folder.QueueInsert(films[0], [Path.GetFullPath("/other/private.mkv")], QueueInsertMode.PlayNext);
        if (queue == "added what is there")
            Assert.Null(folder.QueueInsert(films[0], [films[1]], QueueInsertMode.Append));
        if (queue == "next is what is there")
            Assert.Equal(1, folder.QueueInsert(films[0], [films[1]], QueueInsertMode.PlayNext));
        Private(true);
        _player.Opens(films[0], folder);
        if (queue == "listing")
            _player.Queue = null;
        Resume.QueueOpened(privateSession: true);
        Assert.False(_return.ChosenAnew(MediaLane.Video)); // not in the session
        Private(false);
        Assert.Equal(released, _return.ChosenAnew(MediaLane.Video));
        Assert.Equal((!released, !released), (Resume.Withheld, Resume.Guest));
        Assert.Equal(!released, Resume.OpensFromPrivate(inQueue: true)); // the next film
    }

    /// <summary>Its queue waited, was put away for the session, and is the one in front.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // YouTube has not answered yet
    public void The_queue_of_a_waiting_video_is_like_any_other_once_that_is_chosen_while_it_plays(bool plays)
    {
        StartInAVideo();
        SetPrivate(true);
        _return.Open(Page);
        if (plays)
            _return.Plays(300, 600);
        SetPrivate(false);
        Assert.NotNull(Resume.PutAway);

        int loads = _player.Loads.Count;
        Playlist queue = _player.Queue!;
        queue.Repeat = RepeatMode.All;
        Assert.True(_return.ChosenAnew(MediaLane.Video));
        Assert.Same(queue, _player.Queue);
        Assert.Equal(RepeatMode.All, _player.Queue!.Repeat);
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.Equal(Page, _player.Queue.Current);
        Assert.True(_player.Active);
        Assert.Equal(loads, _player.Loads.Count); // it goes on
        Assert.Null(Resume.PutAway);
        Assert.Equal((false, false), (Resume.Withheld, Resume.Guest));
        Assert.Equal(!plays, _core.OnDisk); // it may still fail
        _return.Plays(301, 600);
        Assert.False(_core.OnDisk);
        _player.Place = 301;
        Assert.Equal((Page, 301.0), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    /// <summary>The queue was changed in the session, or another one with the same video was chosen there. What the viewer
    /// does afterwards does not change that.</summary>
    [Theory]
    [InlineData("added to")]
    [InlineData("in another order")]
    [InlineData("a playlist")]
    [InlineData("added to, and later too")]
    [InlineData("in another order, and changed later")]
    public void Another_queue_with_the_waiting_video_stays_as_it_is_and_private(string queue)
    {
        var waiting = _core.Take([Page, File, "/films/last.mkv"], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        SetPrivate(true);
        if (queue == "a playlist")
        {
            _player.Opens(Page, new Playlist([Page, "/films/private.mkv"], Page, sort: false));
            Resume.QueueOpened(privateSession: true);
        }
        else
        {
            _return.Open(Page);
        }
        _return.Plays(300, 600);
        if (queue.StartsWith("added to", StringComparison.Ordinal))
            _player.Queue!.QueueInsert(Page, ["/films/private.mkv"], QueueInsertMode.Append);
        else if (queue.StartsWith("in another order", StringComparison.Ordinal))
            _player.Queue!.Reorder(1, 2);
        _player.Queue!.Repeat = RepeatMode.All;
        SetPrivate(false);
        if (queue is "added to, and later too" or "in another order, and changed later")
            _player.Queue!.QueueInsert(Page, ["/films/added.mkv"], QueueInsertMode.Append);
        Playlist before = _player.Queue!;
        string[] entries = [.. before.Items];

        Assert.False(_return.ChosenAnew(MediaLane.Video));
        Assert.Same(before, _player.Queue);
        Assert.Equal(entries, before.Items);
        Assert.Equal(RepeatMode.All, before.Repeat); // and plays on as the session has left it
        Assert.Equal((true, true), (Resume.Withheld, Resume.Guest));
        Assert.True(Resume.OpensFromPrivate(inQueue: true));
        Assert.NotNull(Resume.PutAway);
        _player.Closes(); // the one that waited, with what the viewer has done to it since the session
        string[] later = queue.EndsWith("later too", StringComparison.Ordinal) || queue.EndsWith("changed later", StringComparison.Ordinal)
            ? ["/films/added.mkv"] : [];
        Assert.Equal([Page, File, "/films/last.mkv", .. later], _player.Queue!.Items);
    }

    /// <summary>A step of the viewer after the session makes no other queue of it.</summary>
    [Theory]
    [InlineData("added to")]
    [InlineData("next")]
    [InlineData("in another order")]
    [InlineData("taken out of")]
    [InlineData("cleared")]
    [InlineData("the one of the session taken out")]
    public void The_queue_of_a_waiting_video_is_like_any_other_also_when_the_viewer_has_changed_it_since(string queue)
    {
        const string Last = "/films/last.mkv", Added = "/films/added.mkv", Private = "/films/private.mkv";
        var waiting = _core.Take([Page, File, Last], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        Playlist front = _player.Queue!;
        if (queue == "the one of the session taken out")
            front.QueueInsert(Page, [Private], QueueInsertMode.Append);
        SetPrivate(false);
        string[] left;
        switch (queue)
        {
            case "added to":
                front.QueueInsert(Page, [Added], QueueInsertMode.Append);
                left = [Page, File, Last, Added];
                break;
            case "next":
                front.QueueInsert(Page, [Added], QueueInsertMode.PlayNext);
                left = [Page, Added, File, Last];
                break;
            case "in another order":
                Assert.True(front.Reorder(1, 2));
                left = [Page, Last, File];
                break;
            case "taken out of":
                Assert.True(front.Remove(1));
                left = [Page, Last];
                break;
            case "cleared":
                Assert.True(front.ClearQueue());
                left = [Page];
                break;
            default:
                Assert.True(front.Remove(3));
                left = [Page, File, Last];
                break;
        }

        Assert.True(_return.ChosenAnew(MediaLane.Video));

        Assert.Same(front, _player.Queue);
        Assert.Equal(left, front.Items);
        Assert.Null(Resume.PutAway);
        Assert.Equal((false, false), (Resume.Withheld, Resume.Guest));
        Assert.False(Resume.OpensFromPrivate(inQueue: true));
        Assert.Equal(left, Quit()!.Value.Items);
    }

    /// <summary>What the session has taken out of Up Next is not lost when the viewer chooses the video that is left.</summary>
    [Theory]
    [InlineData(false, new[] { Page, File, "/films/last.mkv" })]
    [InlineData(true, new[] { Page, "/films/last.mkv" })] // it took one out, and the viewer has cleared the rest afterwards
    public void A_queue_that_a_session_has_cleared_comes_back_also_when_its_video_is_chosen(bool viewerClears, string[] left)
    {
        var waiting = _core.Take([Page, File, "/films/last.mkv"], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        if (viewerClears)
            Assert.True(_player.Queue!.Remove(2));
        else
            Assert.True(_player.Queue!.ClearQueue());
        SetPrivate(false);
        if (viewerClears)
            Assert.True(_player.Queue!.ClearQueue());

        Assert.True(_return.ChosenAnew(MediaLane.Video));

        Assert.Equal([Page], _player.Queue!.Items);
        Assert.Equal((false, false), (Resume.Withheld, Resume.Guest)); // it is written to History
        _player.Closes();
        Assert.Equal(left, _player.Queue!.Items);
    }

    /// <summary>The next start brings them back with the queue, so they are of the same time as its entries.</summary>
    [Theory]
    [InlineData(false, false, false)]
    [InlineData(true, false, false)] // it was shuffled and repeated before the session
    [InlineData(false, true, false)] // the viewer has set them since
    [InlineData(false, false, true)] // the session has taken the others out
    public void How_a_session_has_shuffled_and_repeated_a_queue_goes_once_its_video_is_chosen(bool before, bool since, bool cleared)
    {
        string[] rows = [Page, .. Enumerable.Range(0, 12).Select(i => $"/films/{i}.mkv")];
        var waiting = _core.Take(rows, 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        if (before)
            (_player.Queue!.Repeat, _player.Queue.Shuffle) = (RepeatMode.All, true);
        int[] order = [.. _player.Queue!.ShuffledOrder];
        _return.CameBack(waiting);
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        Playlist front = _player.Queue!;
        front.Repeat = RepeatMode.One;
        front.Shuffle = false;
        front.Shuffle = true;
        if (cleared)
            Assert.True(front.ClearQueue());
        SetPrivate(false);
        if (since)
            (front.Repeat, front.Shuffle) = (RepeatMode.Off, false);
        if (since)
            (front.Repeat, front.Shuffle) = (RepeatMode.All, true);

        Assert.True(_return.ChosenAnew(MediaLane.Video));

        Assert.Same(front, _player.Queue);
        Assert.Equal((before || since ? RepeatMode.All : RepeatMode.Off, before || since), (front.Repeat, front.Shuffle));
        if (!since)
            Assert.Equal(cleared ? [] : order, front.ShuffledOrder);
    }

    /// <summary>The video was closed in the session and opened again, so the queue in front is another one than before. What the
    /// viewer sets there after the session is not taken back with what the session has set.</summary>
    [Theory]
    [InlineData("in the session", true)]
    [InlineData("in the session", false)] // they set nothing: what the session has set goes
    [InlineData("chosen in the session, opened after it", true)]
    [InlineData("the queue comes to it after the session", true)]
    public void What_the_viewer_sets_after_the_session_stays_also_when_the_video_was_opened_again_in_it(string opened, bool sets)
    {
        const string Last = "/films/last.mkv", Private = "/films/private.mkv", Added = "/films/added.mkv";
        var waiting = _core.Take([Page, File, Last], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        _player.Closes();
        int switches = Resume.PrivateSwitches;
        bool comes = opened.StartsWith("the queue", StringComparison.Ordinal), late = opened.StartsWith("chosen", StringComparison.Ordinal);
        var front = new Playlist(comes ? [Private, Page] : [Page], comes ? Private : Page, sort: false) { Repeat = RepeatMode.One };
        if (!late)
        {
            _player.Opens(front.Current!, front);
            _return.QueueOpened(MediaLane.Video);
            _return.Plays(100, 600);
        }
        SetPrivate(false);
        if (late)
        {
            _return.OpensAcross(switches);
            _player.Opens(Page, front);
            _return.QueueOpened(MediaLane.Video);
            Resume.OpenedSince(switches);
        }
        if (comes)
        {
            _player.Opens(Page, front);
            _return.Plays(100, 600);
            Assert.True(front.Remove(0));
        }
        Assert.NotNull(Resume.PutAway);
        if (sets)
        {
            (front.Repeat, front.Shuffle) = (RepeatMode.All, true);
            _return.Plays(120, 600);
        }

        Assert.True(_return.ChosenAnew(MediaLane.Video));

        Assert.Same(front, _player.Queue);
        Assert.Equal((sets ? RepeatMode.All : RepeatMode.Off, sets), (front.Repeat, front.Shuffle));
        front.QueueInsert(Page, [Added], QueueInsertMode.Append);
        _player.Closes(); // and the one from before has it too
        Assert.Equal([Page, File, Last, Added], _player.Queue!.Items);
        Assert.Equal((sets ? RepeatMode.All : RepeatMode.Off, sets), (_player.Queue.Repeat, _player.Queue.Shuffle));
    }

    /// <summary>The viewer has not seen the queue from before in it, so they do not let that go.</summary>
    [Fact]
    public void Taking_the_video_out_of_another_queue_with_it_leaves_the_one_from_before()
    {
        StartInAVideo();
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        _player.Closes();
        var front = new Playlist([Page, "/films/other.mkv"], Page, sort: false);
        _player.Opens(Page, front);
        _return.QueueOpened(MediaLane.Video);
        SetPrivate(false);
        _return.Plays(310, 600);
        _player.Opens("/films/other.mkv", front);
        _return.Plays(5, 600);
        Assert.True(front.Remove(0));
        _player.Closes();
        Assert.Equal((Page, false), (_player.Shown, _player.Active));
        Assert.Equal([Page, File], _player.Queue!.Items);
    }

    /// <summary>Whatever a session and the viewer after it do to the queue: once it is like any other, nothing of the session is
    /// in it, and without a step in the session it always is. OKP_RANDOM_CHOSEN = "seed count" tries more of them.</summary>
    [Fact]
    public void A_queue_that_is_chosen_again_never_shows_what_a_session_has_put_into_it()
    {
        int[] wanted = [.. (Environment.GetEnvironmentVariable("OKP_RANDOM_CHOSEN") ?? "1 300").Split(' ').Select(int.Parse)];
        var random = new Random(wanted[0]);
        int released = 0, withSession = 0;
        for (int turn = 0; turn < wanted[1]; turn++)
        {
            using var one = new JellyfinQueueReturnTests();
            (bool given, bool touched) = one.Chosen(random, turn);
            released += given ? 1 : 0;
            withSession += given && touched ? 1 : 0;
        }
        Assert.InRange(released, wanted[1] / 10, wanted[1]);
        Assert.InRange(withSession, 1, wanted[1]); // it can be, when the viewer has taken out what the session put in
    }

    private (bool Released, bool Touched) Chosen(Random random, int turn)
    {
        string[] rows = [Page, .. Enumerable.Range(0, random.Next(5)).Select(i => $"/films/{(char)('a' + i)}.mkv")];
        int added = 0;
        var waiting = _core.Take(rows, 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        SetPrivate(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        Playlist front = _player.Queue!;
        var steps = new List<string>();
        var mayGo = new HashSet<string>(); // what the viewer has taken out
        (RepeatMode Repeat, bool Shuffle) before = (front.Repeat, front.Shuffle), modes = before;
        bool Steps(int count, string folder)
        {
            bool any = false;
            for (; count > 0; count--)
            {
                int at = random.Next(front.Count), to = random.Next(front.Count), kind = random.Next(folder == "/films/" ? 8 : 7);
                string file = $"{folder}{++added}.mkv";
                string[] was = [.. front.Items];
                bool done = kind switch
                {
                    0 => front.QueueInsert(Page, [file], QueueInsertMode.Append) is not null,
                    1 => front.QueueInsert(Page, [file], QueueInsertMode.PlayNext) is not null,
                    2 => at != to && front.Reorder(at, to),
                    3 or 7 => front.Items[at] != Page && front.Remove(at),
                    4 => Turn(() => front.Repeat = front.Repeat == RepeatMode.All ? RepeatMode.One : RepeatMode.All),
                    5 => Turn(() => front.Shuffle = !front.Shuffle),
                    _ => random.Next(3) == 0 && front.ClearQueue(),
                };
                any |= done && kind is not (4 or 5);
                if (folder == "/films/")
                {
                    mayGo.UnionWith(was.Except(front.Items));
                    modes = (kind == 4 ? front.Repeat : modes.Repeat, kind == 5 ? front.Shuffle : modes.Shuffle);
                }
                if (done)
                    steps.Add($"{folder} {kind} {at} {to}");
            }
            return any;
        }
        static bool Turn(Action turn)
        {
            turn();
            return true;
        }
        bool touched = random.Next(3) > 0 && Steps(random.Next(1, 4), "/private/");
        if (random.Next(4) == 0) // it is closed there and opened again
        {
            touched = true;
            _player.Closes();
            front = new Playlist([Page, .. Enumerable.Range(0, random.Next(3)).Select(i => $"/private/anew{i}.mkv")], Page, sort: false)
            {
                Repeat = front.Repeat, Shuffle = front.Shuffle,
            };
            _player.Opens(Page, front);
            _return.QueueOpened(MediaLane.Video);
            _return.Plays(300, 600);
            steps.Add("opened anew");
        }
        modes = before;
        SetPrivate(false);
        Steps(random.Next(7), "/films/");

        bool given = _return.ChosenAnew(MediaLane.Video);

        string what = $"turn {turn}: {string.Join("; ", steps)} -> {string.Join(' ', front.Items)}";
        Assert.True(given || touched, what);
        string[] still = Resume.PutAway?.Queue is { } waits ? [.. waits.Items] : [.. front.Items];
        Assert.True(rows.All(row => still.Contains(row) || mayGo.Contains(row)), $"{what}; lost, there is {string.Join(' ', still)}");
        if (given)
        {
            Assert.True(modes == (front.Repeat, front.Shuffle), $"{what}; {front.Repeat} {front.Shuffle}, not {modes}");
            Assert.False(front.Items.Any(item => item.StartsWith("/private/", StringComparison.Ordinal)), what);
            Assert.False(Quit()!.Value.Items.Any(item => item.StartsWith("/private/", StringComparison.Ordinal)), what);
        }
        else if (Resume.PutAway?.Queue is { } kept)
        {
            Assert.False(kept.Items.Any(item => item.StartsWith("/private/", StringComparison.Ordinal)), what);
        }
        return (given, touched);
    }

    /// <summary>The viewer has cleared Up Next around it, or opened it alone in the session.</summary>
    [Theory]
    [InlineData(true, false)]
    [InlineData(true, true)] // the queue was of an earlier session
    [InlineData(false, false)]
    public void A_waiting_video_that_is_alone_in_the_queue_is_like_any_other_once_it_is_chosen(bool cleared, bool guest)
    {
        StartInAVideo();
        if (guest)
            Resume.QueueReturned(withheld: true, guest: true);
        SetPrivate(true);
        if (cleared)
        {
            _return.Open(Page);
        }
        else
        {
            _player.Opens(Page, new Playlist([Page], Page, sort: false));
            Resume.QueueOpened(privateSession: true);
        }
        _return.Plays(300, 600);
        SetPrivate(false);
        if (cleared)
            Assert.True(_player.Queue!.ClearQueue());
        Assert.NotNull(Resume.PutAway);

        Assert.True(_return.ChosenAnew(MediaLane.Video));
        Assert.Equal((false, false), (Resume.Withheld, Resume.Guest));
        _player.Queue!.QueueInsert(Page, ["/films/added.mkv"], QueueInsertMode.Append);
        Assert.False(Resume.OpensFromPrivate(inQueue: true)); // it is written to History
        Assert.Equal(cleared, Resume.PutAway is null);
        if (cleared)
            Assert.Equal([Page, "/films/added.mkv"], Quit()!.Value.Items);
        _player.Closes();
        string[]? left = cleared ? null : [Page, File, "/films/added.mkv"]; // the viewer has added it since the session
        Assert.Equal(left, _player.Queue?.Items);
    }

    /// <summary>The private session takes its location, and it gets a new one afterwards.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // something of the session has played meanwhile
    public Task A_film_that_waited_through_a_private_session_is_as_the_viewer_left_it(bool other) => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        Start();
        await SettledAsync();
        Assert.Null(_player.LoadedWith);
        FilmLeft left = new(new FilmLook { Audio = 2, SubtitleDelay = 0.5, LoopFrom = 3 }, new HandTracks(new HandTrack(2, [])));
        _player.Left = left;
        _return.Plays(300, 7200);
        foreach (bool on in new[] { true, false })
        {
            SetPrivate(on);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
            if (on && other)
            {
                _player.Left = null;
                OpenInPrivate();
                _player.Closes();
            }
        }
        await SettledAsync();
        Assert.Equal(2, _player.Loads.Count(load => JellyfinPlayback.IsStream(load.Stream)));
        Assert.Equal((left.Look, left.ByHand), (_player.LoadedWith!.Look, _player.LoadedWith.ByHand));
    });

    private static readonly FilmLeft Loop = new(new FilmLook { SubtitleDelay = 0.5, LoopFrom = 3 }, new HandTracks(new HandTrack(2, [])));

    /// <summary>The film plays, as the viewer has set it, and a private session begins and ends.</summary>
    /// <param name="away">The server is, once the session is over.</param>
    private async Task WaitThroughASessionAsync(bool away = false)
    {
        SaveSignIn();
        Start();
        await SettledAsync();
        _player.Left = Loop;
        _return.Plays(300, 7200);
        SetPrivate(true);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _player.Left = null;
        _away = away;
        SetPrivate(false);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
    }

    /// <summary>The server did not give the file, and the viewer presses Retry.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the account has given it another location meanwhile
    public Task A_film_that_did_not_load_is_as_the_viewer_left_it_at_the_second_attempt_too(bool moved) => Ui.RunAsync(async () =>
    {
        await WaitThroughASessionAsync();
        Assert.Equal(Loop, _player.LoadedWith);
        string first = _player.Shown!;
        _player.Active = false; // it failed
        if (moved)
        {
            _player.Choice++; // else it loads by itself
            await _app.Service.RefreshAsync();
            await SettledAsync();
        }
        int loads = _player.Loads.Count;
        _player.Choice++;
        _return.Open(_player.Shown!);
        await SettledAsync();
        Assert.Equal(loads + 1, _player.Loads.Count);
        Assert.Equal(moved, first != _player.Shown);
        Assert.Equal(Loop, _player.LoadedWith);

        _return.Plays(310, 7200); // from here on it is what the viewer makes of it now
        _return.Open(_player.Shown!);
        Assert.Null(_player.LoadedWith);
    });

    [Fact]
    public Task What_was_kept_for_a_film_does_not_replace_what_is_chosen_in_another_one_since() => Ui.RunAsync(async () =>
    {
        await WaitThroughASessionAsync(away: true);
        Assert.Equal(_film, _return.Front!.Row);
        _away = false;
        _player.Choice++;
        _return.Open(_later);
        await SettledAsync();
        Assert.Equal(_player.Queue!.Items[2], _player.Shown);
        Assert.Null(_player.LoadedWith);
        _return.Plays(5, 7200);
        _player.Choice++;
        _return.Open(_player.Queue.Items[1]); // Previous
        await SettledAsync();
        Assert.Equal(_player.Queue.Items[1], _player.Shown);
        Assert.Null(_player.LoadedWith);
    });

    /// <summary>The server refused what played in it. Its next entry may never have been open.</summary>
    [Theory]
    [InlineData(null, 0)]
    [InlineData(95.0, 95)]
    public void A_queue_that_has_stopped_is_there_after_a_restart(double? remembered, double starts)
    {
        string own = Path.GetFullPath("/music/own.flac");
        var queue = new Playlist([Path.GetFullPath("/music/one.flac"), own], own, sort: false);
        void Leave() => Resume.Quit(FrontQueue.Stopped(queue, remembered, autoAdvance: false, MediaLane.Music),
            privateSession: false, resume: true, TimeSpan.FromSeconds(1));
        Leave();
        Assert.Equal((own, starts), (_core.Kept!.Value.Current, _core.Kept.Value.Position));
        Assert.Equal(queue.Items, _core.Kept.Value.Items);

        Resume.QueueOpened(privateSession: true); // one of a private session leaves nothing
        Leave();
        Assert.Null(_core.Kept);
    }

    /// <summary>The viewer has opened it after the session, and so it has a location in the queue in front. The copy that was put
    /// away has none.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task A_Jellyfin_title_of_the_queue_opens_after_the_session(bool chosen) => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        var waiting = _core.Take([Page, _film], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        await SettledAsync();
        foreach (bool on in new[] { true, false })
        {
            SetPrivate(on);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
            if (on)
                _return.Open(Page);
            _return.Plays(300, 600);
        }
        _player.Choice++;
        _return.Open(_film);
        await SettledAsync();
        Assert.NotNull(Resume.PutAway);
        Assert.NotEqual(_film, _player.Queue!.Items[1]);
        Assert.Equal(_player.Queue.Items[1], _player.Shown);
        if (chosen)
        {
            _player.Opens(Page, _player.Queue);
            _return.Plays(310, 600);
            Assert.True(_return.ChosenAnew(MediaLane.Video)); // it is the same queue
            Assert.False(Resume.Guest);
        }
        else
        {
            _player.Closes();
            Assert.Equal(Page, _return.Front!.Row);
            Assert.True(_return.Knows(_player.Queue.Items[1]));
            await SettledAsync();
        }
        string title = _player.Queue.Items[1];
        Assert.NotEqual(_film, title);
        Assert.True(_return.Knows(title));
        _player.Choice++;
        _return.Open(title);
        await SettledAsync();
        Assert.Equal(title, _player.Loads[^1].Stream);
    });

    /// <summary>Its rows are the same text, and get two locations.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public Task A_title_that_stands_in_the_queue_twice_is_as_private_as_it_was_in_both_places(bool isPrivate) => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        var queue = _core.Take([_film, _film, File], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, _film, false);
        _return.CameBack(queue);
        await SettledAsync();
        string[] first = [.. _player.Queue.Items.Take(2)];
        Assert.Equal(2, first.Distinct().Count());
        _history.Opened(first[0], byViewer: true, fromPrivate: isPrivate);

        await _app.Service.SignOutAsync();
        Assert.Equal([_film, _film], _player.Queue.Items.Take(2));
        Assert.Equal(isPrivate, _history.IsFromPrivate(_film));
        await _app.SignInAsync();
        await SettledAsync();
        Assert.Empty(first.Intersect(_player.Queue.Items));
        Assert.All(_player.Queue.Items.Take(2), title => Assert.Equal(isPrivate, _history.IsFromPrivate(title)));
        Assert.False(_history.IsFromPrivate(_film));
    });

    /// <summary>A song of the session, and the video from before it waits. That is of the other lane, and stays.</summary>
    [Fact]
    public void Choosing_a_song_once_more_does_not_cost_the_video_that_was_put_away()
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        Assert.True(_return.ChosenAnew(MediaLane.Music));
        Assert.False(Resume.Guest);
        Assert.NotNull(Resume.PutAway);
        _player.Closes();
        AssertTheVideoWaits();
    }

    private void SetPrivate(bool on)
    {
        _history.Private = on;
        Private(on);
    }

    /// <summary>YouTube has not answered yet when the session ends.</summary>
    [Theory]
    [InlineData(true, true)]
    [InlineData(true, false)]
    [InlineData(false, true)] // it was started before the session
    public void A_video_that_is_looked_up_when_the_session_ends_is_as_private_as_its_start(bool inTheSession, bool plays)
    {
        void Play()
        {
            _return.Open(Page);
            _history.Opened(Page, byViewer: true);
        }
        StartInAVideo();
        if (!inTheSession)
            Play();
        SetPrivate(true);
        if (inTheSession)
            Play();
        SetPrivate(false);
        Assert.True(_player.Active);
        Assert.Equal(inTheSession, _history.IsFromPrivate(Page));
        Assert.Equal(inTheSession, Resume.Guest);
        Assert.Equal(inTheSession, Resume.OpensFromPrivate(inQueue: true)); // the file after it
        if (!inTheSession)
            return;
        Assert.True(_core.OnDisk);
        if (plays)
        {
            _return.Plays(Left, 600);
            Assert.True(_history.IsFromPrivate(Page));
            _player.Closes();
        }
        else
        {
            _player.Active = false;
            _return.PageFailed(Page, "This video is private.");
            _return.Settle();
        }
        AssertTheVideoWaits();
    }

    /// <summary>The file before it was played in the session, and has ended after it.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the viewer chose it on Home, in History or in the YouTube window
    public void The_waiting_video_is_the_next_one_of_a_private_queue_unless_the_viewer_chooses_it(bool inQueue)
    {
        var queue = _core.Take([File, Page], 1, Left);
        (_player.Queue, _player.Shown, _player.Active) = (queue.Playlist, Page, false);
        _return.CameBack(queue);
        SetPrivate(true);
        _player.Opens(File, _player.Queue!);
        _return.Plays(5, 600);
        SetPrivate(false);
        Assert.NotNull(Resume.PutAway);

        Assert.Equal(!inQueue, _return.PlaysPage(Page, inQueue: inQueue));
        Assert.Equal(inQueue, Resume.Guest);
        Assert.Equal(inQueue, Resume.PutAway is not null);
        Assert.Equal(inQueue, Resume.OpensFromPrivate(Page, inQueue, _player.Queue, File, returning: false, wasPrivate: false));
    }

    /// <summary>It was open when the session began, which closed it, and a song was played in there.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // of an earlier session
    public Task A_film_that_was_put_away_waits_under_a_song_as_it_was(bool isPrivate) => Ui.RunAsync(async () =>
    {
        await StartedAsync();
        _history.Opened(_player.Shown!, byViewer: true, fromPrivate: isPrivate);
        if (isPrivate)
            Resume.QueueReturned(withheld: true, guest: true);
        SetPrivate(true);
        Assert.True(_history.IsFromPrivate(_film));
        PlayASong();
        SetPrivate(false);
        Assert.Null(Resume.PutAway);
        Assert.Equal(_film, _player.Parked!.Source);
        Assert.Equal((isPrivate, isPrivate), (_history.IsFromPrivate(_film), _player.Parked.Guest));
    });

    private void AssertTheVideoWaits(double position = Left)
    {
        Assert.Equal(new WaitingTitle(Page, position, "", IsPage: true), _return.Front);
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.Equal((Page, position), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void What_a_private_session_adds_to_the_waiting_queue_goes_and_the_queue_stays(bool underASong)
    {
        StartInAVideo();
        if (underASong)
            PlayASong();
        Private(true);
        var queue = underASong ? _player.Parked!.Queue! : _player.Queue!;
        queue.QueueInsert(Page, ["/films/private.mkv"], QueueInsertMode.PlayNext);
        Private(false);
        if (underASong)
        {
            Assert.Equal([Page, File], _player.Parked!.Queue!.Items);
            Assert.Equal((Page, Left), (Quit(_player.Parked)!.Value.Current, _core.Kept!.Value.Position));
            Assert.Equal([Page, File], _core.Kept!.Value.Items);
            return;
        }
        AssertTheVideoWaits();

        _return.Open(Page); // Play, and it plays
        _return.Plays(Left, 600);
        Assert.False(_core.OnDisk);
        _player.Place = 90;
        Assert.Equal((Page, 90.0), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    /// <summary>The video that waited plays in a private session and after it. Of the changes to its queue, those of the
    /// session go with it.</summary>
    [Theory]
    [InlineData("closed")]
    [InlineData("a song")]
    [InlineData("quit")]
    [InlineData("its card")]
    public void What_the_viewer_changes_after_a_private_session_stays_with_the_queue(string way)
    {
        PlaysThroughASession();
        _player.Queue!.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.PlayNext);
        _player.Queue.QueueInsert(Page, ["/films/last.mkv"], QueueInsertMode.Append);
        _player.Queue.Repeat = RepeatMode.All;
        string[] expected = [Page, "/films/after.mkv", File, "/films/last.mkv"];

        if (way == "quit")
        {
            var front = _return.Close(null, MediaLane.Video, autoAdvance: true)!;
            Assert.Equal((RepeatMode.All, true), (front.Playlist!.Repeat, front.PutAway));
            Assert.Equal(expected, front.Playlist.Items);
            return;
        }
        ParkedLane? parked = null;
        if (way == "a song")
        {
            _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
            _return.QueueOpened(MediaLane.Music);
            parked = _player.Parked!;
            Assert.Equal((RepeatMode.All, false), (parked.Repeat, parked.Shuffle)); // the buttons follow these
        }
        else if (way == "its card")
        {
            _player.Opens("/films/other.mkv", _player.Queue); // a step within the queue, which Home knows nothing of
            Assert.True(_return.PlaysPage(Page));
        }
        else
        {
            _player.Closes();
            Assert.Equal(new WaitingTitle(Page, Left, "", IsPage: true), _return.Front);
        }
        Playlist queue = parked?.Queue ?? _player.Queue!;
        Assert.Equal((RepeatMode.All, Page), (queue.Repeat, queue.Current));
        Assert.Equal(expected, queue.Items);
        Assert.Equal(expected, Quit(parked)!.Value.Items);
    }

    /// <summary>In the session the viewer adds a film, takes one out and has the queue repeat one.</summary>
    private void PlaysThroughASession()
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        _player.Queue!.QueueInsert(Page, ["/films/private.mkv"], QueueInsertMode.PlayNext);
        Assert.True(_player.Queue.RemoveMedia(File));
        _player.Queue.Repeat = RepeatMode.One;
        Private(false);
        Assert.NotNull(Resume.PutAway);
    }

    [Fact]
    public void Nothing_of_the_session_stays_with_the_queue_when_the_viewer_changes_nothing_after_it()
    {
        PlaysThroughASession();
        _player.Closes();
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.Equal(RepeatMode.Off, _player.Queue.Repeat);
    }

    [Fact]
    public void Another_private_session_adds_nothing_and_takes_nothing_of_what_was_changed_before_it()
    {
        PlaysThroughASession();
        _player.Queue!.QueueInsert(Page, ["/films/between.mkv"], QueueInsertMode.Append);
        Private(true);
        _player.Queue.QueueInsert(Page, ["/films/private2.mkv"], QueueInsertMode.Append);
        _player.Queue.Repeat = RepeatMode.All;
        Private(false);
        _player.Queue.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.Append);
        _player.Closes();
        Assert.Equal([Page, File, "/films/between.mkv", "/films/after.mkv"], _player.Queue!.Items);
        Assert.Equal(RepeatMode.Off, _player.Queue.Repeat);
    }

    [Fact]
    public void What_was_added_after_a_private_session_and_left_History_does_not_come_back_at_the_next_start()
    {
        PlaysThroughASession();
        _player.Queue!.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.Append);
        _return.HistoryRemoved(["/films/after.mkv"], null);
        _player.Closes();
        Assert.True(Resume.Withheld);
        Assert.Equal([Page, File, "/films/after.mkv"], _player.Queue!.Items);
    }

    /// <summary>It plays when it is moved to the Recycle Bin: the player unloads it, and only then takes it out of its queues.</summary>
    [Fact]
    public void What_was_added_after_a_private_session_and_is_gone_does_not_come_back_and_costs_no_queue()
    {
        PlaysThroughASession();
        _player.Queue!.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.PlayNext);
        _player.Opens("/films/after.mkv", _player.Queue);
        (_player.Queue, _player.Shown, _player.Active, _player.Place) = (null, null, false, null);
        _return.RemoveMedia("/films/after.mkv");
        _return.HistoryRemoved(["/films/after.mkv"], null);
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.False(Resume.Withheld);
        Assert.True(_core.OnDisk);
        Assert.Equal([Page, File], Quit()!.Value.Items);
    }

    /// <summary>The queue has gone on, and the viewer takes the video out of it.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_video_that_the_viewer_takes_out_after_the_session_does_not_come_back(bool clears)
    {
        PlaysThroughASession();
        _player.Queue!.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.PlayNext);
        _player.Opens("/films/after.mkv", _player.Queue);
        Assert.True(clears ? _player.Queue.ClearQueue() : _player.Queue.RemoveMedia(Page));
        _player.Closes();
        Assert.Null(_return.Front);
        Assert.Null(_player.Queue);
        Assert.False(_core.OnDisk);
        Assert.Null(Quit());
    }

    /// <summary>In the session the viewer changes how the queue plays, and nothing plays.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void Play_modes_of_a_private_session_go_with_it_when_the_video_only_waited(bool repeats)
    {
        StartInAVideo();
        Private(true);
        if (repeats)
            _player.Queue!.Repeat = RepeatMode.All;
        else
            _player.Queue!.Shuffle = true;
        Private(false);
        Assert.Equal((RepeatMode.Off, false), (_player.Queue!.Repeat, _player.Queue.Shuffle));
        AssertTheVideoWaits();
    }

    /// <summary>In the session something else of its queue plays, and after it the film, which gets a location then.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    [InlineData(false, true)]
    public Task A_Jellyfin_film_that_is_watched_on_after_the_session_waits_where_it_was_left(bool chosen, bool again = false) => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        var waiting = _core.Take([_film, File], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, _film, false);
        _return.CameBack(waiting);
        await SettledAsync();
        SetPrivate(true);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _player.Opens(File, _player.Queue!);
        _return.Plays(10, 600);
        SetPrivate(false);
        Assert.NotNull(Resume.PutAway);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _player.Choice++;
        _return.Open(_player.Queue!.Items[0]);
        await SettledAsync();
        Assert.True(_player.Active);
        Assert.NotEqual(_film, _player.Shown);
        _return.Plays(Left, 7200);
        _return.Plays(3000, 7200);
        _player.Left = Loop;
        if (chosen)
        {
            Assert.True(_return.ChosenAnew(MediaLane.Video)); // it is the same queue
            Assert.Equal((null, false), (Resume.PutAway, Resume.Guest));
            return;
        }
        if (again) // another session begins while it plays, and something else plays in that
        {
            SetPrivate(true);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
            _player.Left = null;
            _player.Opens(File, _player.Queue!);
            _return.Plays(10, 600);
            SetPrivate(false);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
        }
        _player.Closes();
        Assert.Equal(3000, _return.Front!.Position);
        Assert.Equal(2, _player.Queue!.Items.Count);
        await SettledAsync();
        Assert.Equal((Loop.Look, Loop.ByHand), (_player.LoadedWith!.Look, _player.LoadedWith.ByHand)); // and as it was left
    });

    /// <summary>In the session the viewer turns the subtitles of another entry off. After it they open the film, change nothing
    /// and close it, and its queue goes on.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the film had been left with a look of its own
    public Task Tracks_chosen_in_the_session_reach_neither_the_film_that_waited_nor_History(bool looked) => Ui.RunAsync(async () =>
    {
        var tracks = new FilmTracks();
        FilmLook? look = looked ? new() { Subtitle = 2, SubtitleDelay = 0.8 } : null;
        Player player = _player;
        player.Tracks = tracks;
        SaveSignIn();
        var waiting = _core.Take([_film, File], 0, Left);
        (player.Queue, player.Shown, player.Active) = (waiting.Playlist, _film, false);
        _return.CameBack(waiting);
        await SettledAsync();
        player.Left = look is null ? null : new(look, null);
        SetPrivate(true);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        player.Opens(File, player.Queue!);
        Assert.Equal(1, player.LoadTracks(null));
        tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        SetPrivate(false);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();

        player.Choice++;
        _return.Open(player.Queue!.Items[0]);
        await SettledAsync();
        Assert.True(player.Active);
        Assert.Equal(looked ? new FilmLeft(look, new()) : null, player.LoadedWith);
        if (looked)
            player.Left = player.Left! with { Look = look }; // with its delay, as the engine has it
        player.Closes();
        await SettledAsync();
        Assert.Equal((looked ? 2 : 1, looked ? 0.8 : 0), (player.LoadedWith!.Look!.Subtitle, player.LoadedWith.Look.SubtitleDelay));

        player.Opens(File, player.Queue!);
        _history.Opened(File, byViewer: false, again: false, fromPrivate: false, reached: false);
        _history.Record(File, 100, 600, subtitleId: player.LoadTracks(null));
        Assert.Equal(1, _history.Get(File)!.SubtitleId);
    });

    /// <summary>The same with a YouTube video that waited. It opens as a step of the queue that plays on, and then the viewer
    /// chooses it on Home, so that its queue is one like any other.</summary>
    [Fact]
    public void Tracks_chosen_in_the_session_do_not_go_on_after_the_video_that_waited()
    {
        var tracks = _player.Tracks = new FilmTracks();
        StartInAVideo();
        Playlist queue = _player.Queue!;
        Private(true);
        _player.Opens(File, queue);
        Assert.Equal(1, _player.LoadTracks(null));
        tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        Private(false);

        Assert.False(_return.PlaysPage(Page, inQueue: true));
        _player.Opens(Page, queue);
        Assert.Equal(1, _player.LoadTracks(null));
        Assert.True(_return.ChosenAnew(MediaLane.Video));
        _player.Opens(File, queue);
        _history.Opened(File, byViewer: false);
        _history.Record(File, 100, 600, subtitleId: _player.LoadTracks(null));
        Assert.Equal(1, _history.Get(File)!.SubtitleId);
    }

    /// <summary>What plays was chosen in the session, and tracks in it. After the session the viewer chooses it once more, and its
    /// queue goes on.</summary>
    [Theory]
    [InlineData(false)] // the folder of a file
    [InlineData(true)] // the video that waited, with its queue
    public void Tracks_chosen_in_the_session_end_when_the_viewer_goes_on_outside_of_it(bool waited)
    {
        var tracks = _player.Tracks = new FilmTracks();
        StartInAVideo();
        Playlist queue = _player.Queue!;
        if (!waited)
            _player.Closes();
        Private(true);
        if (waited)
        {
            _player.Opens(Page, queue);
        }
        else
        {
            queue = new Playlist(["/films/one.mkv", File], "/films/one.mkv", sort: false) { OfFolder = true };
            _player.Opens("/films/one.mkv", queue);
            _return.QueueOpened(MediaLane.Video);
        }
        _player.LoadTracks(null);
        tracks.ChoseAudio(1, [new(1)]);
        tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        Private(false);
        tracks.ChoseSubtitle(2, [new(1), new(2)], second: true); // since then
        Assert.True(_return.ChosenAnew(MediaLane.Video));
        Assert.Equal((null, null, 2), (tracks.ByHand.Audio?.Number, tracks.ByHand.Subtitle?.Number, tracks.ByHand.SecondSubtitle?.Number));
        _player.Opens(File, queue);
        _history.Opened(File, byViewer: false);
        _history.Record(File, 100, 600, subtitleId: _player.LoadTracks(null));
        Assert.Equal(1, _history.Get(File)!.SubtitleId);
    }

    /// <summary>What the viewer chooses after the session goes on over what waited before it.</summary>
    [Fact]
    public void A_track_chosen_after_the_session_goes_on_over_the_video_that_waited()
    {
        var tracks = _player.Tracks = new FilmTracks();
        StartInAVideo();
        Playlist queue = _player.Queue!;
        Private(true);
        _player.Opens(File, queue);
        _player.LoadTracks(null);
        Private(false);
        tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        Assert.False(_return.PlaysPage(Page, inQueue: true));
        _player.Opens(Page, queue);
        Assert.Equal(-1, _player.LoadTracks(null));
    }

    /// <summary>The same with a Jellyfin film.</summary>
    [Fact]
    public Task A_track_chosen_after_the_session_goes_on_over_the_film_that_waited() => Ui.RunAsync(async () =>
    {
        var tracks = _player.Tracks = new FilmTracks();
        SaveSignIn();
        var waiting = _core.Take([_film, File], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, _film, false);
        _return.CameBack(waiting);
        await SettledAsync();
        _player.Left = null;
        SetPrivate(true);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _player.Opens(File, _player.Queue!);
        _player.LoadTracks(null);
        SetPrivate(false);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        _player.Choice++;
        _return.Open(_player.Queue!.Items[0]);
        await SettledAsync();
        Assert.True(_player.Active);
        Assert.Equal(-1, _player.Left!.Look!.Subtitle);
    });

    /// <summary>The video that waited was parked under a song in the session, and the viewer chooses it after that.</summary>
    [Fact]
    public void A_film_that_is_chosen_after_the_session_is_as_it_was_before_it()
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        var look = new FilmLook { Speed = 1.5, OfSession = true };
        var parked = new ParkedLane(MediaLane.Video, Page, _player.Queue) { Position = 300, Look = look, ByHand = new(new HandTrack(2, [])), Guest = true };
        Assert.Same(parked, _return.AsBefore(parked)); // it is of the session still
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        (_player.Parked, _player.ParkedQueue) = (parked, parked.Queue);
        Resume.QueueOpened(privateSession: true);
        Private(false);
        Assert.NotNull(Resume.PutAway);
        ParkedLane anew = _return.AsBefore(parked);
        Assert.Equal((null, null), (anew.Look, anew.ByHand));
        Assert.Equal((parked.Source, parked.Position, true), (anew.Source, anew.Position, anew.Guest));
    }

    /// <summary>The viewer opens it by its card, and that ends the wait for the first answer.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void The_video_that_waited_brings_its_queue_also_while_YouTube_has_not_answered(bool fromStart)
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        Private(false);
        Assert.NotNull(Resume.PutAway);
        Assert.True(_return.PlaysPage(Page, fromStart));
        Assert.Null(Resume.PutAway);
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.Equal((Page, fromStart ? 0 : Left), (_player.Loads[^1].Stream, _player.Loads[^1].Start));
        Assert.True(_core.OnDisk); // it may still fail
        _return.Plays(5, 600);
        Assert.False(Resume.Guest);
    }

    /// <summary>Another title of the queue plays between two sessions, with what was chosen in the first one.</summary>
    [Fact]
    public Task Tracks_chosen_in_the_session_do_not_come_back_with_another_title() => Ui.RunAsync(async () =>
    {
        _player.Tracks = new FilmTracks();
        SaveSignIn();
        var waiting = _core.Take([Page, File, _later], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        await SettledAsync();
        async Task Switch(bool on)
        {
            SetPrivate(on);
            await _app.Service.PrivateChangedAsync();
            await SettledAsync();
        }
        async Task OpenTheOther()
        {
            _player.Choice++;
            _return.Open(_player.Queue!.Items[2]);
            await SettledAsync();
            Assert.Equal((_player.Queue.Items[2], true), (_player.Shown, _player.Active));
        }
        await Switch(true);
        _player.Opens(File, _player.Queue!);
        _player.LoadTracks(null);
        _player.Tracks.ChoseSubtitle(-1, [new(1), new(2)]);
        await Switch(false);
        await OpenTheOther();
        Assert.Equal(-1, _player.Left!.Look!.Subtitle); // it is of the queue of the session
        await Switch(true);
        await Switch(false);
        Assert.Equal((Page, false), (_player.Shown, _player.Active)); // the queue from before is back
        await OpenTheOther();
        Assert.Null(_player.LoadedWith);
    });

    /// <summary>What was chosen in the session is an entry of the queue that waits, and opens in it only after the session.
    /// The viewer goes on with that queue.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // they take out what waits
    public void What_the_viewer_changes_after_a_late_open_of_the_session_stays_with_the_queue(bool takesOut)
    {
        StartInAVideo();
        Playlist queue = _player.Queue!;
        Private(true);
        int switches = Resume.PrivateSwitches;
        Private(false);
        Assert.Null(Resume.PutAway);
        _return.OpensAcross(switches);
        _player.Opens(File, queue);
        Resume.OpenedSince(switches);
        queue.QueueInsert(File, ["/films/after.mkv"], QueueInsertMode.Append);
        if (takesOut)
            Assert.True(queue.RemoveMedia(Page));
        _player.Closes();
        if (takesOut)
            Assert.Null(_return.Front);
        else
            Assert.Equal([Page, File, "/films/after.mkv"], _player.Queue!.Items);
    }

    /// <summary>What was chosen in the session opens after it, over the queue that plays on, and then the account goes with the
    /// locations of its titles.</summary>
    [Fact]
    public Task A_title_that_loses_its_location_meanwhile_is_not_taken_for_a_change_of_the_viewer() => Ui.RunAsync(async () =>
    {
        SaveSignIn();
        var waiting = _core.Take([Page, _film], 0, Left);
        (_player.Queue, _player.Shown, _player.Active) = (waiting.Playlist, Page, false);
        _return.CameBack(waiting);
        await SettledAsync();
        SetPrivate(true);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _return.Open(Page);
        _return.Plays(300, 600);
        int switches = Resume.PrivateSwitches;
        Playlist live = _player.Queue!;
        SetPrivate(false);
        Assert.NotNull(Resume.PutAway);
        await _app.Service.PrivateChangedAsync();
        await SettledAsync();
        _player.Choice++;
        _return.Open(_film);
        await SettledAsync();
        Assert.NotEqual(_film, live.Items[1]); // now it has one

        _return.OpensAcross(switches);
        _player.Opens("/films/private.mkv", new Playlist(["/films/private.mkv"], "/films/private.mkv", sort: false));
        _return.QueueOpened(MediaLane.Video);
        Resume.OpenedSince(switches);
        await _app.Service.SignOutAsync();
        await SettledAsync();
        _player.Closes();
        Assert.Equal([Page, _film], _player.Queue!.Items);
    });

    /// <summary>A queue tells what is done to it only after a private session, while the one from before it is put away.</summary>
    [Theory]
    [InlineData("closed")]
    [InlineData("another opens")]
    [InlineData("chosen anew")]
    [InlineData("a song")]
    [InlineData("taken out")]
    public void An_ordinary_queue_and_one_in_a_private_session_remember_nothing(string end)
    {
        StartInAVideo();
        Playlist queue = _player.Queue!;
        Assert.Null(queue.Follower);
        Private(true);
        _return.Open(Page);
        _return.Plays(300, 600);
        Assert.Null(queue.Follower);
        Private(false);
        Assert.NotNull(queue.Follower);
        queue.QueueInsert(Page, ["/films/after.mkv"], QueueInsertMode.Append);
        Private(true); // once more
        Assert.Null(queue.Follower);
        Private(false);
        Assert.NotNull(queue.Follower);

        if (end == "closed")
        {
            _player.Closes();
        }
        else if (end == "another opens")
        {
            _player.Opens(File, new Playlist([File], File, sort: false));
            _return.QueueOpened(MediaLane.Video);
        }
        else if (end == "chosen anew")
        {
            Assert.True(_return.ChosenAnew(MediaLane.Video));
        }
        else if (end == "a song")
        {
            _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
            _return.QueueOpened(MediaLane.Music);
        }
        else
        {
            _player.Opens(File, queue);
            Assert.True(queue.RemoveMedia(Page));
            _player.Closes();
        }
        Assert.Null(Resume.PutAway);
        Assert.Null(queue.Follower);
        Assert.Null(_player.Queue?.Follower);
    }

    /// <summary>The queue of the session is another one. What is added to that goes with it.</summary>
    [Fact]
    public void What_is_added_to_a_queue_of_the_session_does_not_come_to_the_one_that_waited()
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        _player.Queue!.QueueInsert("/films/private.mkv", ["/films/after.mkv"], QueueInsertMode.Append);
        _player.Closes();
        AssertTheVideoWaits();
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)] // still open when the player closes
    public void What_a_private_session_opened_costs_no_queue_when_it_is_closed_after_it(bool closed)
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        Assert.Equal("/films/private.mkv", _player.Shown); // it plays on
        if (closed)
        {
            _player.Closes();
            Assert.True(_core.OnDisk);
            AssertTheVideoWaits();
            return;
        }
        Assert.Equal((Page, Left), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    [Fact]
    public void The_video_that_played_in_a_private_session_waits_again_where_it_was()
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        _return.Plays(Left, 600);
        _return.Plays(300, 600);
        Private(false);
        _player.Closes();
        AssertTheVideoWaits();
    }

    [Fact]
    public void A_place_chosen_in_a_private_session_goes_with_it()
    {
        StartInAVideo();
        Private(true);
        Assert.True(_return.PlaysPage(Page, fromStart: true));
        _player.Active = false;
        _return.PageFailed(Page, "This video is private.");
        Assert.Equal(0, _return.Front!.Position);
        Private(false);
        AssertTheVideoWaits();

        // Looked up over a private session, it goes on, and its queue is one like any other.
        _return.Open(Page);
        Private(true);
        Private(false);
        Assert.True(_player.Active);
        Assert.False(Resume.Withheld);
        _return.Plays(Left, 600);
        Assert.False(_core.OnDisk);
    }

    [Fact]
    public void Something_opened_after_the_private_session_replaces_what_was_put_away()
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        _player.Opens(File, new Playlist([File], File, sort: false));
        Assert.True(_core.OnDisk);
        _return.QueueOpened(MediaLane.Video);
        Assert.False(_core.OnDisk);
        _player.Closes();
        Assert.Null(_return.Front);
    }

    /// <summary>A film of the session was parked under a song before its folder was listed, so its queue is new when it comes
    /// back after the session.</summary>
    [Fact]
    public void A_film_of_the_session_that_is_brought_back_after_it_replaces_nothing()
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        const string Film = "/films/private.mkv";
        var parked = new ParkedLane(MediaLane.Video, Film, null) { Withheld = true, Guest = true };
        _player.Opens(Film, new Playlist([Film], Film, sort: false));
        _return.QueueOpened(MediaLane.Video, parked);
        Resume.QueueReturned(parked.Withheld, parked.Guest);
        Assert.Equal((true, false), (_core.OnDisk, _core.Replaced));
        _player.Closes();
        AssertTheVideoWaits();

        // Chosen by the viewer, it does.
        _player.Opens(Film, new Playlist([Film], Film, sort: false));
        _return.QueueOpened(MediaLane.Video);
        Assert.True(_core.Replaced);
    }

    /// <summary>What only waited is put away whole, so the session makes no private queue of it.</summary>
    [Fact]
    public void A_video_that_only_waited_through_a_private_session_has_a_queue_like_any_other()
    {
        StartInAVideo();
        Private(true);
        Assert.True(Resume.Guest);
        Private(false);
        Assert.False(Resume.Guest);
        Assert.False(Resume.OpensFromPrivate(inQueue: true));
        Private(true);
        OpenInPrivate();
        Private(false);
        Assert.True(Resume.OpensFromPrivate(inQueue: true));
        _player.Closes();
        AssertTheVideoWaits();
        Assert.False(Resume.Guest);
    }

    [Fact]
    public void What_was_chosen_in_a_private_session_and_opens_after_it_costs_no_queue()
    {
        StartInAVideo();
        Private(true);
        int switches = Resume.PrivateSwitches; // a folder, which has to be read first
        Private(false);
        _return.OpensAcross(switches);
        _player.Opens("/films/private.mkv", new Playlist(["/films/private.mkv"], "/films/private.mkv", sort: false));
        Resume.QueueOpened(privateSession: false);
        Resume.OpenedSince(switches);
        Assert.True(_core.OnDisk);
        Assert.True(Resume.Withheld);
        _player.Closes();
        AssertTheVideoWaits();
    }

    [Fact]
    public void A_song_chosen_in_a_private_session_that_opens_after_it_leaves_no_old_copy_of_the_queue()
    {
        StartInAVideo();
        Private(true);
        int switches = Resume.PrivateSwitches;
        Private(false);
        _return.OpensAcross(switches);
        PlayASong();
        Resume.QueueOpened(privateSession: false);
        Resume.OpenedSince(switches);
        _return.Settle();
        Assert.True(Resume.Withheld); // the song
        Assert.Null(Resume.PutAway);
        Assert.True(_core.OnDisk);

        // Back to the video, which plays now.
        var parked = _player.Parked!;
        (_player.Queue, _player.Shown, _player.Active) = (parked.Queue, Page, false);
        (_player.Parked, _player.ParkedQueue) = (null, null);
        Resume.QueueReturned(parked.Withheld);
        _return.Returned(Page, Left);
        _return.Open(Page);
        _return.Plays(Left, 600);
        Assert.False(_core.OnDisk);
        _player.Place = 300;
        Assert.Equal(300, Quit()!.Value.Position);
    }

    [Theory]
    [InlineData(420, true, 420)]
    [InlineData(420, false, 420)]
    [InlineData(599.5, true, 0)] // to its end
    [InlineData(599.5, false, 0)]
    public void A_video_started_in_a_private_session_and_watched_on_after_it_waits_where_it_was_left(
        double left, bool closed, double kept)
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        _return.Plays(Left, 600);
        _return.Plays(300, 600);
        Private(false);
        _return.Plays(301, 600);
        _return.Plays(left, 600);
        if (closed)
        {
            _player.Closes();
            AssertTheVideoWaits(kept);
            return;
        }
        Assert.Equal((Page, kept), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    [Theory]
    [InlineData(false, Left)]
    [InlineData(true, 0)]
    public void The_card_of_the_video_brings_its_queue_while_something_private_is_still_open(bool fromStart, double place)
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Assert.False(_return.PlaysPage(Page)); // in the session it is a video like any other
        Private(false);
        Assert.False(_return.PlaysPage("https://www.youtube.com/watch?v=OtherVid_-2"));
        Assert.Empty(_player.Loads);

        Assert.True(_return.PlaysPage(Page, fromStart));
        Assert.Equal((Page, place, false), _player.Loads.Single());
        Assert.Equal([Page, File], _player.Queue!.Items);
        Assert.True(_core.OnDisk); // it may still fail
        Assert.False(Resume.Withheld);
        _return.Plays(Left, 600);
        Assert.False(_core.OnDisk);
        _player.Place = 90;
        Assert.Equal((Page, 90.0), (Quit()!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File], _core.Kept!.Value.Items);
    }

    [Fact]
    public void A_quit_in_a_private_session_keeps_what_was_queued_before_it()
    {
        StartInAVideo();
        _player.Queue!.QueueInsert(Page, ["/films/public.mkv"], QueueInsertMode.Append);
        Private(true);
        OpenInPrivate();
        Assert.Equal((Page, Left), (Quit(isPrivate: true)!.Value.Current, _core.Kept!.Value.Position));
        Assert.Equal([Page, File, "/films/public.mkv"], _core.Kept!.Value.Items);
    }

    [Fact]
    public void A_song_after_a_private_session_plays_over_the_queue_that_was_put_away()
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        _player.Opens(Song, new Playlist([Song], Song, sort: false), parks: true);
        _return.QueueOpened(MediaLane.Music);
        Assert.True(_core.OnDisk);
        Assert.False(Resume.Withheld); // the song
        Assert.Equal([Page, File], _player.Parked!.Queue!.Items);
        Assert.True(_return.IsPage(_player.Parked.Source));
        Assert.Equal((Page, Left), (Quit(_player.Parked)!.Value.Current, _core.Kept!.Value.Position));
    }

    [Fact]
    public void A_refusal_of_the_private_session_is_not_told_after_it()
    {
        StartInAVideo();
        Private(true);
        _return.Open(Page);
        _player.Active = false;
        _return.PageFailed(Page, "Turn Private session off and try again.");
        Private(false);
        AssertTheVideoWaits();
    }

    [Fact]
    public void A_file_that_is_gone_does_not_come_back_with_the_queue()
    {
        StartInAVideo();
        Private(true);
        _player.Queue!.RemoveMedia(File);
        _return.RemoveMedia(File);
        Private(false);
        Assert.Equal([Page], _player.Queue!.Items);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void What_left_History_while_it_was_put_away_waits_at_its_beginning_and_is_not_kept(bool cleared)
    {
        StartInAVideo();
        Private(true);
        OpenInPrivate();
        Private(false);
        _return.HistoryRemoved(["/films/other.mkv"], null);
        Assert.True(_core.OnDisk);
        if (cleared)
        {
            Resume.HistoryCleared();
            _return.HistoryCleared(null);
        }
        else
        {
            _return.HistoryRemoved([Page], null);
        }
        Assert.False(_core.OnDisk);
        _player.Closes();
        Assert.Equal((Page, 0.0), (_return.Front!.Row, _return.Front.Position));
        Assert.Null(Quit());
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_waiting_video_that_leaves_History_starts_at_its_beginning(bool cleared)
    {
        void Forget(ParkedLane? parked)
        {
            if (cleared)
                _return.HistoryCleared(parked);
            else
                _return.HistoryRemoved([Page], parked);
        }
        StartInAVideo();
        Forget(null);
        Assert.Equal(0, _return.Front!.Position);

        StartInAVideo();
        PlayASong();
        Forget(_player.Parked);
        Assert.Equal(0, _return.PlaceOf(_player.Parked!));

        StartInAVideo();
        (_player.Parked, _player.ParkedQueue) = (null, null);
        _return.Open(Page); // it is looked up
        Forget(null);
        _player.Active = false;
        _return.PageFailed(Page, "No network.");
        Assert.Equal(0, _return.Front!.Position);
    }

    /// <summary>The player as its view tells and serves it.</summary>
    private sealed class Player : IQueueReturnPlayer
    {
        public Playlist? Queue { get; set; }
        public Playlist? ParkedQueue { get; set; }
        public ParkedLane? Parked { get; set; }
        public string? Shown { get; set; }
        public bool Active { get; set; }
        public double? Place { get; set; }
        public int Choice { get; set; }
        public List<(string Stream, double Start, bool Paused)> Loads { get; } = [];
        public List<string> Said { get; } = [];
        public bool KeptPage { get; private set; } // of the last load
        public JellyfinQueueReturn? Return { get; set; }
        public QueueResume? Resume { get; set; }

        /// <summary>The viewer opens something.</summary>
        /// <param name="parks">It is a song, and the film is parked.</param>
        public void Opens(string path, Playlist queue, bool parks = false)
        {
            Return!.Leave(parks);
            Choice++;
            if (Active)
                Return.Plays(0, 7200); // the playhead goes back while the file before is still the open one
            queue.SetCurrent(path);
            (Queue, Shown, Active, Place) = (queue, path, true, 0);
        }

        public FilmLeft? Left { get; set; }
        public FilmLeft? LoadedWith { get; private set; }

        /// <summary>The real ones, for a test that has the player pass on what was chosen by hand.</summary>
        public FilmTracks? Tracks { get; set; }

        /// <summary>An entry of the queue is loaded with its tracks, as the player does it.</summary>
        /// <returns>The subtitles that play, or -1 for none. Without a choice the first ones do.</returns>
        public int LoadTracks(FilmLeft? left)
        {
            if (left is not null)
                Tracks!.Resumes(left);
            Tracks!.Opens(Tracks.Next(new(), recorded: false, inQueue: true, left?.Look));
            return Tracks.Loaded([new(1)], [new(1), new(2)]).Subtitle ?? 1;
        }

        public bool Load(JellyfinPlayback playback, bool paused, bool keepPage, FilmLeft? left)
        {
            LoadedWith = left;
            Opens(playback.Stream, Queue!);
            if (Tracks is not null)
                Left = new(new FilmLook { Subtitle = LoadTracks(left) }, Tracks.ByHand);
            (Place, KeptPage) = (playback.Start, keepPage);
            Loads.Add((playback.Stream, playback.Start, paused));
            return true;
        }

        public HandTracks DropSession(HandTracks? before) => Tracks?.DropSession(before) ?? new();

        public void PlayPage(string page, double position)
        {
            Opens(page, Queue!);
            Place = null; // it is looked up first
            Loads.Add((page, position, false));
        }

        public ParkedLane Waiting(WaitingTitle title) => new(MediaLane.Video, title.Row, Queue)
        {
            Position = title.Position, NotOpened = true, Look = Return!.LeftOf(title.Row)?.Look, ByHand = Return.LeftOf(title.Row)?.ByHand,
            Withheld = Resume!.Withheld, Guest = Resume.Guest,
        };

        public void PutBack(ParkedLane queue, bool parked)
        {
            if (parked)
                (Parked, ParkedQueue) = (queue, queue.Queue);
            else
                (Queue, Shown, Active, Place) = (queue.Queue, queue.Source, false, null);
        }

        /// <summary>The viewer closes what is open.</summary>
        public void Closes()
        {
            Return!.Leave(parks: false);
            Choice++;
            (Queue, Shown, Active, Place) = (null, null, false, null);
            Return.Settle();
        }

        public void ShowWaiting(string row) => (Shown, Active, Place) = (row, false, null);

        public void Renamed(string row) => Shown = row;

        /// <summary>What the queue went on with by itself.</summary>
        public List<string?> WentOn { get; } = [];

        public void GoOn() => WentOn.Add(Queue!.AutoAdvanceOver(Return!.CannotOpen));

        public void Refresh() { }

        public void Say(string message) => Said.Add(message);
    }
}
