using OkPlayer.Core;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests.YouTube;

/// <summary>A playlist as the player's queue. A delegate stands in for the shared core and yt-dlp.</summary>
public sealed class YouTubePlaylistOpenerTests
{
    /// <summary>Only a step that never happens uses this up.</summary>
    private static readonly TimeSpan Never = TimeSpan.FromSeconds(60);

    private const string Page = "https://www.youtube.com/playlist?list=PL1";

    private static string Video(int number) => $"https://www.youtube.com/watch?v=fixture{number:0000}";

    private static YouTubePlaylist Songs(int count, string? title = "Evening Transit", bool truncated = false) =>
        new(title, [.. Enumerable.Range(1, count).Select(i => new YouTubePlaylistEntry(Video(i), $"Song {i}"))],
            truncated, 500);

    private static YouTubePlaylistOpener Opener(YouTubePlaylist playlist) => new((_, _) => playlist);

    private static async Task<Playlist> OpenAsync(YouTubePlaylistOpener opener)
    {
        var answer = await opener.ReadAsync(Page, () => false);
        Assert.Null(answer!.Problem);
        opener.Started(answer.Queue!);
        return answer.Queue!;
    }

    /// <summary>A yt-dlp that answers when the test says so, whatever it was told meanwhile.</summary>
    private sealed class SlowReader
    {
        private readonly TaskCompletionSource<YouTubePlaylist> _answer = new();
        private readonly TaskCompletionSource<CancellationToken> _asked = new();

        public Task<CancellationToken> Asked => _asked.Task.WaitAsync(Never);
        public void Answer(YouTubePlaylist playlist) => _answer.SetResult(playlist);

        public YouTubePlaylist Read(string page, CancellationToken cancellation)
        {
            _asked.SetResult(cancellation);
            return _answer.Task.GetAwaiter().GetResult();
        }
    }

    [Fact]
    public async Task A_playlist_is_a_queue_in_its_order_with_titles_and_its_name()
    {
        int asked = 0;
        var opener = new YouTubePlaylistOpener((page, _) =>
        {
            Assert.Equal(Page, page);
            asked++;
            return Songs(500);
        });

        var answer = await opener.ReadAsync(Page, () => false, () => RepeatMode.All);

        Assert.Equal(1, asked);
        Assert.Null(answer!.Notice);
        var queue = answer.Queue!;
        Assert.Equal(Enumerable.Range(1, 500).Select(Video), queue.Items);
        Assert.Equal(Video(1), queue.Current);
        Assert.Equal(Video(2), queue.PeekNext);
        Assert.Equal(RepeatMode.All, queue.Repeat);
        Assert.Equal("Evening Transit \u00B7 500", QueueHeader.For(queue)!.Text);
        var rows = new UpNextRows(new QueueSearch((_, _) => true), opener.TitleOf, _ => false);
        rows.Show(queue);
        Assert.Equal("Song 1", rows[0].Title);
        Assert.Equal("Song 500", rows[499].Title);
        Assert.False(opener.Reading);
    }

    [Fact]
    public async Task What_was_left_out_of_a_long_playlist_is_said()
    {
        var answer = await Opener(Songs(500, truncated: true)).ReadAsync(Page, () => false);
        Assert.Equal("Only the first 500 playlist entries were read.", answer!.Notice);
        Assert.Equal(500, answer.Queue!.Count);
    }

    [Fact]
    public async Task A_video_that_is_there_twice_does_not_send_the_queue_round_in_a_circle()
    {
        var list = new YouTubePlaylist(null,
            [new(Video(1), "One"), new(Video(2), null), new(Video(1), "One"), new(Video(3), "Three")], false, 500);
        var opener = Opener(list);
        var queue = await OpenAsync(opener);

        var played = new List<string> { queue.Current! };
        while (queue.Next() is { } next && played.Count < 10)
            played.Add(next);

        Assert.Equal([Video(1), Video(2), Video(3)], played);
        Assert.Null(opener.TitleOf(Video(2)));
        Assert.Equal("IN THE QUEUE \u00B7 3", QueueHeader.For(queue)!.Text);
    }

    [Fact]
    public async Task Cancelling_ends_the_wait_and_yt_dlp_and_a_late_answer_does_not_count()
    {
        var slow = new SlowReader();
        var opener = new YouTubePlaylistOpener(slow.Read);
        var reading = opener.ReadAsync(Page, () => false);
        Assert.True(opener.Reading);
        var token = await slow.Asked;

        opener.Cancel();

        Assert.False(opener.Reading);
        Assert.Null(await reading.WaitAsync(Never)); // although yt-dlp has not answered
        Assert.True(token.IsCancellationRequested);
        slow.Answer(Songs(2));
        Assert.Null(opener.TitleOf(Video(1)));
    }

    [Fact]
    public async Task Something_else_that_is_chosen_ends_it()
    {
        var slow = new SlowReader();
        var opener = new YouTubePlaylistOpener(slow.Read) { Watch = TimeSpan.FromMilliseconds(1) };
        bool other = false;
        var reading = opener.ReadAsync(Page, () => Volatile.Read(ref other));
        var token = await slow.Asked;
        Assert.False(reading.IsCompleted);

        Volatile.Write(ref other, true);

        Assert.Null(await reading.WaitAsync(Never));
        Assert.True(token.IsCancellationRequested);
        Assert.False(opener.Reading);
        slow.Answer(Songs(2));
    }

    [Fact]
    public async Task An_answer_that_comes_after_something_else_was_chosen_does_not_count()
    {
        bool other = false;
        var opener = new YouTubePlaylistOpener((_, _) =>
        {
            Volatile.Write(ref other, true); // chosen while yt-dlp was printing the answer
            return Songs(2);
        }) { Watch = Never };
        Assert.Null(await opener.ReadAsync(Page, () => Volatile.Read(ref other)));

        other = false;
        opener = new YouTubePlaylistOpener((_, _) =>
        {
            Volatile.Write(ref other, true);
            throw new YouTubePlaylistException("timeout", "Title", "Message");
        }) { Watch = Never };
        Assert.Null(await opener.ReadAsync(Page, () => Volatile.Read(ref other)));
    }

    [Fact]
    public async Task A_second_playlist_replaces_the_first()
    {
        var slow = new SlowReader();
        var opener = new YouTubePlaylistOpener(
            (page, cancellation) => page == Page ? slow.Read(page, cancellation) : Songs(3, "Second"));
        var first = opener.ReadAsync(Page, () => false);
        await slow.Asked;

        var second = await opener.ReadAsync(Page + "2", () => false);

        Assert.Null(await first.WaitAsync(Never));
        Assert.Equal("Second", second!.Queue!.Origin.Name);
        Assert.False(opener.Reading);
        slow.Answer(Songs(2, "First"));
    }

    [Theory]
    [InlineData("tool-missing", null, "yt-dlp is not installed", "yt-dlp.exe")]
    [InlineData("bot-check", null, "YouTube asked for a bot check", "not a bot")]
    [InlineData("extractor-error", "Unable to download API page: getaddrinfo failed", "Couldn't reach YouTube", "internet connection")]
    [InlineData("extractor-error", "YouTube said: The playlist does not exist.", "Core title", "Core message")]
    [InlineData("unavailable", null, "Core title", "Core message")]
    [InlineData("timeout", null, "Core title", "Core message")]
    public async Task A_playlist_that_cannot_be_read_has_a_reason_and_no_queue(
        string kind, string? reason, string title, string message)
    {
        var opener = new YouTubePlaylistOpener(
            (_, _) => throw new YouTubePlaylistException(kind, "Core title", "Core message", reason));

        var answer = await opener.ReadAsync(Page, () => false);

        Assert.Null(answer!.Queue);
        Assert.Equal(title, answer.Problem!.Value.Title);
        Assert.Contains(message, answer.Problem.Value.Message);
        Assert.Equal("youtube playlist failed: " + kind, answer.LogLine);
        Assert.False(opener.Reading);
    }

    [Fact]
    public async Task An_unexpected_failure_shows_and_logs_none_of_its_text()
    {
        var opener = new YouTubePlaylistOpener((_, _) => throw new IOException("private detail"));
        var answer = await opener.ReadAsync(Page, () => false);
        Assert.DoesNotContain("private", answer!.Problem!.Value.Message);
        Assert.Equal("youtube playlist failed: IOException", answer.LogLine);
    }

    [Fact]
    public async Task Videos_that_are_gone_at_the_start_leave_the_queue_but_not_without_end()
    {
        var opener = Opener(Songs(9));
        var queue = await OpenAsync(opener);

        Assert.Equal(Video(2), opener.NextStart(queue, Video(1), YouTubeErrorKind.Unavailable));
        Assert.Equal(Video(2), queue.Current);
        Assert.Equal(8, queue.Count);
        Assert.Equal(Video(3), opener.NextStart(queue, Video(2), YouTubeErrorKind.PrivateVideo));
        Assert.Null(opener.NextStart(queue, Video(3), YouTubeErrorKind.Unavailable)); // the third attempt was the last
        Assert.Equal(Video(3), queue.Current);
        Assert.Equal(Video(4), queue.PeekNext); // the viewer can go on from here
    }

    [Theory]
    [InlineData(YouTubeErrorKind.Network)]
    [InlineData(YouTubeErrorKind.BotCheck)]
    [InlineData(YouTubeErrorKind.SignInRequired)]
    [InlineData(YouTubeErrorKind.ToolMissing)]
    public async Task A_failure_that_is_not_about_the_video_skips_nothing(YouTubeErrorKind error)
    {
        var opener = Opener(Songs(3));
        var queue = await OpenAsync(opener);
        Assert.Null(opener.NextStart(queue, Video(1), error));
        Assert.Equal(3, queue.Count);
    }

    [Fact]
    public async Task Only_the_start_of_the_queue_in_front_is_skipped()
    {
        var opener = Opener(Songs(3));
        var queue = await OpenAsync(opener);
        opener.Found(); // the first one plays
        queue.Next();
        Assert.Null(opener.NextStart(queue, Video(2), YouTubeErrorKind.Unavailable));

        queue = await OpenAsync(opener);
        queue.Next(); // the viewer went on while the first one was looked up
        Assert.Null(opener.NextStart(queue, Video(2), YouTubeErrorKind.Unavailable));

        await OpenAsync(opener);
        var other = new Playlist([Video(1), Video(2)], Video(1), sort: false);
        Assert.Null(opener.NextStart(other, Video(1), YouTubeErrorKind.Unavailable));
        Assert.Equal(2, other.Count);

        opener = Opener(Songs(1));
        queue = await OpenAsync(opener);
        Assert.Null(opener.NextStart(queue, Video(1), YouTubeErrorKind.Unavailable)); // nothing follows
        Assert.Equal(1, queue.Count);
    }
}
