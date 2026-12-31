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

    [Fact]
    public void A_false_end_does_not_confirm_a_seek()
    {
        _place.Asked(1, 480);
        _place.Rejected(1, true);
        Assert.False(_place.Observe(480, false, true, restart: true));
        Assert.Equal(42, _place.Leaving);
        Assert.False(_place.Observe(480.1, false, false));
        Assert.Equal(42, _place.Played);
        _place.Observe(480.2, false, false);
        Assert.True(_place.Observe(480.3, false, false));
        Assert.Equal(480.3, _place.Played);
    }

    [Fact]
    public void The_first_settled_picture_after_a_seek_is_the_place_on_exit_even_during_a_stall()
    {
        _place.Asked(1, 480);
        _place.Rejected(1, true);
        _place.Diagnostic("http: transfer failed");
        _clock.Milliseconds = 5000;
        Assert.False(_place.Observe(480, true, false, restart: true));
        Assert.Equal(42, _place.Leaving);
        Assert.True(_place.Observe(479.5, false, false));
        _clock.Milliseconds = 20000;
        Assert.Equal(479.5, _place.Leaving);
        Assert.Equal(42, _place.Played);
        _place.Observe(479.6, false, false);
        Assert.True(_place.Observe(479.7, false, false));
        Assert.Equal(479.7, _place.Played);
    }

    [Fact]
    public void A_second_unanswered_seek_keeps_the_first_settled_picture()
    {
        _place.Diagnostic("http: Will reconnect");
        _place.Asked(1, 300);
        _place.Rejected(1, true);
        Assert.True(_place.Observe(299.5, false, false, restart: true));
        _place.Asked(2, 500);
        _place.Rejected(2, true);
        _place.Observe(500, true, false);
        _clock.Milliseconds = 5000;
        Assert.Equal(299.5, _place.Leaving);
    }

    [Theory]
    [InlineData(0, -1)]
    [InlineData(600, -1)]
    [InlineData(600, 0)]
    [InlineData(600, 1000000)]
    public void An_early_eof_never_completes_the_film_or_advances_the_queue(double duration, long size)
    {
        _place.Observe(240, false, false, duration: duration);
        Assert.False(_place.Observe(600, false, true));
        Assert.False(_place.Ended(duration, 300000, size));
        Assert.Equal(240, _place.Leaving);
    }

    [Theory]
    [InlineData(250)]
    [InlineData(600)]
    public void The_engine_searching_for_a_last_picture_cannot_hide_an_unread_tail(double target)
    {
        _place.Observe(240, false, false, duration: 600, read: 300000, size: 1000000);
        _place.Diagnostic("http: transfer failed");
        Assert.False(_place.Ended(600));
        _place.Asked(1, target);
        Assert.False(_place.Observe(600, false, false, restart: true));
        _place.Rejected(1, true);
        Assert.False(_place.Observe(600, true, false));
        Assert.False(_place.Observe(600, false, true));
        Assert.False(_place.Ended(600, -1, 0));
        Assert.Equal(240, _place.Leaving);
    }

    [Fact]
    public void A_subtitle_jump_after_a_short_read_can_play_on_and_finish()
    {
        _place.Observe(240, false, false, duration: 600);
        _place.Diagnostic("http: transfer failed");
        Assert.False(_place.Ended(600, 300000, 1000000));
        Assert.False(_place.Observe(220, false, false));
        Assert.False(_place.Observe(220.1, false, false));
        Assert.Equal(240, _place.Leaving);
        Assert.True(_place.Observe(220.2, false, false));
        Assert.Equal(220.2, _place.Leaving);
        foreach (double at in new[] { 599.6, 599.7, 599.8 })
            _place.Observe(at, false, false);
        Assert.True(_place.Ended(600, 999999, 1000000));
    }

    [Theory]
    [InlineData(RepeatMode.Off, "second.flac")]
    [InlineData(RepeatMode.One, "first.flac")]
    public void Seeking_a_local_song_to_the_end_advances_or_repeats(RepeatMode repeat, string expected)
    {
        var queue = new Playlist(["first.flac", "second.flac"], "first.flac", sort: false) { Repeat = repeat };
        var song = new SeekPlace(queue.Current!, _clock);
        song.Observe(42, false, false);
        song.Drag(true);
        song.Asked(1, 60);
        song.Rejected(1, true);
        song.Diagnostic("http: transfer failed"); // an unrelated network read cannot stop a local file
        song.Observe(60, false, true, restart: true, duration: 60);
        Assert.False(song.Ended(60));
        song.Asked(2, 60); // release sends the final target first
        Assert.Equal(expected, song.Drag(false).Ended ? queue.AutoAdvanceOver(_ => false) : null);
        Assert.False(song.Ended(60)); // the last seek can report the end again
        Assert.Equal(60, song.Played);
    }

    [Fact]
    public void A_cancelled_drag_needs_no_final_seek_to_resume_the_clock()
    {
        _place.Drag(true);
        _place.Asked(1, 90);
        _place.Rejected(1, true);
        Assert.False(_place.Observe(88, false, false, restart: true));
        Assert.False(_place.Drag(false).Ended);
        Assert.Equal(88, _place.Settled);
        _clock.Milliseconds = 5000;
        Assert.True(_place.Observe(93, false, false));
        Assert.Equal(93, _place.Played);
        Assert.Equal(93, _place.Leaving);
    }

    [Theory]
    [InlineData(true, 35)]
    [InlineData(false, 35)]
    [InlineData(false, 59.5)]
    public void Holding_the_edge_and_dragging_back_never_finishes_the_song(bool paused, double target)
    {
        var song = new SeekPlace("first.flac", _clock);
        song.Observe(42, false, false, duration: 60);
        song.Drag(true, paused);
        song.Asked(1, 60);
        song.Rejected(1, true);
        Assert.False(song.Ended(60));
        song.Asked(2, target);
        song.Rejected(2, true);
        Assert.False(song.Observe(target, false, false, restart: true, paused: true));
        song.Asked(3, target);
        Assert.Equal((false, !paused), song.Drag(false));
        song.Rejected(3, true);
        Assert.True(song.Observe(target, false, false, restart: true));
        Assert.Equal(target, song.Played);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_late_end_after_a_fast_sweep_restores_the_original_pause(bool paused)
    {
        using var song = new SeekPlace("first.flac", _clock);
        song.Observe(42, false, false, duration: 60);
        song.Drag(true, paused);
        song.Asked(1, 60);
        song.Asked(2, 35);
        Assert.False(song.Ended(60)); // the edge seek reached EOF after the pointer moved
        song.Asked(3, 35);
        Assert.Equal((false, !paused), song.Drag(false, paused: true));
        song.Rejected(3, true);
        Assert.True(song.Observe(35, false, false, restart: true, paused: paused));
        Assert.Equal(35, song.Played);
    }

    [Fact]
    public void Cached_steps_do_not_make_a_confirmed_short_read_a_real_end()
    {
        _place.Observe(180, false, false, duration: 600);
        _place.Diagnostic("http: transfer failed");
        foreach (double at in new[] { 180.1, 180.2, 180.3 })
            _place.Observe(at, false, false, read: 300000, size: 1000000);
        Assert.Equal(180.3, _place.Played);
        Assert.False(_place.Ended(600)); // the byte properties are gone at EOF
        foreach (double at in new[] { 598.0, 598.1, 598.2, 599.9 })
            Assert.False(_place.Observe(at, false, false));
        Assert.False(_place.Ended(600, 999999, 1000000));
        Assert.Equal(180.3, _place.Played);
        Assert.Equal(180.3, _place.Leaving);
    }

    [Fact]
    public void A_reconnect_does_not_freeze_the_clock_after_an_unannounced_jump()
    {
        _place.Diagnostic("http: Will reconnect");
        Assert.False(_place.Observe(62, false, false));
        Assert.False(_place.Observe(62.1, false, false));
        Assert.True(_place.Observe(62.2, false, false));
        Assert.Equal(62.2, _place.Played);
        _place.Asked(1, 90);
        _place.Rejected(1, true);
        Assert.True(_place.Observe(89.5, false, false, restart: true, paused: true));
        _clock.Milliseconds = 10000;
        Assert.Equal(89.5, _place.Settled);
        Assert.Equal(89.5, _place.Leaving);
    }

    [Theory]
    [InlineData(-1, -1)]
    [InlineData(300000, 1000000)]
    [InlineData(999999, 1000000)]
    public void A_reconnect_near_the_real_end_does_not_block_the_queue(long read, long size)
    {
        _place.Observe(59.5, false, false, duration: 60);
        _place.Diagnostic("http: Will reconnect");
        _place.Observe(59.6, false, false);
        _place.Observe(59.7, false, false);
        Assert.True(_place.Observe(59.8, false, false));
        _place.Observe(60, false, true);
        Assert.True(_place.Ended(60, read, size));
    }

    [Fact]
    public void A_seek_to_the_edge_after_reconnecting_can_finish_the_film()
    {
        _place.Diagnostic("http: Will reconnect");
        _place.Asked(1, 600);
        _place.Rejected(1, true);
        Assert.True(_place.Ended(600, 999999, 1000000));
        Assert.Equal(600, _place.Leaving);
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
        Assert.False(_place.Ended(60, 300000, 1000000));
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
