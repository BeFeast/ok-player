using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public sealed class SeekPlaceTests
{
    private sealed class Clock : TimeProvider
    {
        public long Milliseconds { get; set; }
        public override long TimestampFrequency => 1000;
        public override long GetTimestamp() => Milliseconds;
    }

    private readonly Clock _clock = new();
    private readonly SeekPlace _place;

    public SeekPlaceTests()
    {
        OkpCore.EnsureLoaded();
        _place = new SeekPlace("https://example.invalid/film", _clock);
        Assert.True(_place.Observe(42, false, false));
    }

    [Fact]
    public void A_resume_keeps_its_opening_place_even_after_the_first_picture()
    {
        _place.Asked(1, 2400, resume: true);
        _place.Rejected(1, true);
        _place.Observe(2400, true, false);
        _clock.Milliseconds = 10000;
        Assert.Equal(2400, _place.Played);
        Assert.Equal(2400, _place.Leaving);
    }

    [Fact]
    public void An_earlier_restart_does_not_approve_the_next_target()
    {
        _place.Asked(1, 100);
        _place.Asked(2, 480);
        _place.Rejected(1, true);
        Assert.False(_place.Observe(100, false, false, restart: true));
        _place.Rejected(2, true);
        Assert.False(_place.Observe(480, true, false, restart: true));
        Assert.Equal(42, _place.Played);
        _clock.Milliseconds = 2999;
        Assert.Equal(480, _place.Leaving);
        _clock.Milliseconds++;
        Assert.Equal(42, _place.Leaving);
        Assert.True(_place.Observe(478, false, false));
        Assert.Equal(478, _place.Played);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void Neither_a_false_end_nor_a_broken_connection_confirms_a_seek(bool end)
    {
        _place.Asked(1, 480);
        _place.Rejected(1, true);
        if (!end)
            _place.Diagnostic("http: transfer failed");
        Assert.False(_place.Observe(480, false, end, restart: true));
        Assert.Equal(42, _place.Leaving);
        Assert.False(_place.Observe(480.1, false, false));
        Assert.Equal(42, _place.Played);
        _place.Observe(480.2, false, false);
        Assert.True(_place.Observe(480.3, false, false));
        Assert.Equal(480.3, _place.Played);
    }

    [Theory]
    [InlineData(RepeatMode.Off, "second.flac")]
    [InlineData(RepeatMode.One, "first.flac")]
    public void Seeking_a_local_song_to_the_end_advances_or_repeats(RepeatMode repeat, string expected)
    {
        var queue = new Playlist(["first.flac", "second.flac"], "first.flac", sort: false) { Repeat = repeat };
        var song = new SeekPlace(queue.Current!, _clock);
        song.Observe(42, false, false);
        song.Asked(1, 60);
        song.Rejected(1, true);
        song.Diagnostic("http: transfer failed"); // an unrelated network read cannot stop a local file
        song.Observe(60, false, true, restart: true, scrubbing: true);
        Assert.Equal(expected, song.Ended(60) ? queue.AutoAdvanceOver(_ => false) : null);
        Assert.Equal(60, song.Played);
    }

    [Fact]
    public void A_cancelled_drag_needs_no_final_seek_to_resume_the_clock()
    {
        _place.Asked(1, 90);
        _place.Rejected(1, true);
        Assert.False(_place.Observe(88, false, false, restart: true, scrubbing: true));
        Assert.Equal(88, _place.Settled);
        _clock.Milliseconds = 5000;
        Assert.True(_place.Observe(93, false, false));
        Assert.Equal(93, _place.Played);
        Assert.Equal(93, _place.Leaving);
    }

    [Fact]
    public void A_reconnected_film_ends_even_if_the_clock_reports_eof_first()
    {
        _place.Diagnostic("http: transfer failed");
        Assert.False(_place.Ended(60));
        _place.Observe(59.6, false, false);
        _place.Observe(59.7, false, false);
        Assert.True(_place.Observe(59.8, false, false));
        _place.Observe(60, false, true);
        Assert.True(_place.Ended(60));
    }

    [Fact]
    public void A_seek_to_the_end_of_a_healthy_stream_counts_but_a_lost_one_does_not()
    {
        _place.Asked(1, 60);
        _place.Rejected(1, true);
        _place.Observe(60, false, true);
        Assert.True(_place.Ended(60));
        Assert.Equal(60, _place.Played);
        _place.Observe(42, false, false);
        _place.Asked(2, 60);
        _place.Diagnostic("http: transfer failed");
        Assert.False(_place.Ended(60));
        Assert.Equal(42, _place.Leaving);
    }

    [Fact]
    public void Local_seek_and_repeat_keep_their_targets()
    {
        var local = new SeekPlace("film.mkv", _clock);
        local.Observe(42, false, false);
        local.Asked(1, 100);
        _place.Asked(1, 0, repeat: true);
        _clock.Milliseconds = 10000;
        Assert.Equal(100, local.Leaving);
        Assert.Equal(0, _place.Leaving);
    }
}
