using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

/// <summary>What stands in the place of the cover while a song plays: the picture, or the note (#1689).</summary>
public sealed class SongCoverTests
{
    private const string Note = "the note";

    private readonly List<string> _shown = [];
    private readonly Dictionary<string, TaskCompletionSource<string?>> _decoding = [];
    private readonly List<string> _renewed = [];
    private readonly SongCover<string> _cover;

    public SongCoverTests() => _cover = new(
        song => Task.FromResult<string?>(song == "bare" ? null : song + ".png"),
        song => { _renewed.Add(song); return Task.FromResult<string?>(song + " again.png"); },
        file => (_decoding[file] = new()).Task,
        picture => _shown.Add(picture ?? Note));

    [Fact]
    public async Task The_note_stands_until_the_picture_is_decoded()
    {
        Task change = _cover.ChangeAsync("one");
        Assert.Equal([Note], _shown);

        _decoding["one.png"].SetResult("one");
        await change;

        Assert.Equal([Note, "one"], _shown);
        Assert.Empty(_renewed);
    }

    [Fact]
    public async Task A_picture_that_cannot_be_read_is_made_anew_once()
    {
        Task change = _cover.ChangeAsync("one");
        _decoding["one.png"].SetResult(null);
        Assert.Equal([Note], _shown);
        _decoding["one again.png"].SetResult("one");
        await change;

        Assert.Equal([Note, "one"], _shown);
        Assert.Equal(["one"], _renewed);
    }

    [Fact]
    public async Task The_note_stays_when_it_cannot_be_read_twice_or_there_is_none()
    {
        Task change = _cover.ChangeAsync("one");
        _decoding["one.png"].SetResult(null);
        _decoding["one again.png"].SetResult(null);
        await change;
        await _cover.ChangeAsync("bare");

        Assert.Equal([Note, Note], _shown);
        Assert.Equal(["one"], _renewed);
    }

    [Theory]
    [InlineData("two")]
    [InlineData(null)]
    public async Task The_next_song_does_not_get_the_cover_of_the_one_before(string? next)
    {
        Task first = _cover.ChangeAsync("one");
        Task second = _cover.ChangeAsync(next);
        if (next is not null)
            _decoding["two.png"].SetResult("two");
        await second;
        _decoding["one.png"].SetResult("one");
        await first;

        Assert.Equal(next is null ? [Note, Note] : [Note, Note, "two"], _shown);
        Assert.Equal(next, _cover.Song);
    }

    [Fact]
    public async Task A_song_that_is_gone_makes_nothing_anew()
    {
        Task first = _cover.ChangeAsync("one");
        _ = _cover.ChangeAsync(null);
        _decoding["one.png"].SetResult(null);
        await first;

        Assert.Empty(_renewed);
    }
}
