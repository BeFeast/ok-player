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
