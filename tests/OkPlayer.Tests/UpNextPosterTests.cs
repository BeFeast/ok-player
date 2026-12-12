using OkPlayer.App;

namespace OkPlayer.Tests;

public class UpNextPosterTests
{
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void PrivateSessionHidesBothSourcesAndRestoresTheCurrentCover(bool hasPoster)
    {
        var cover = new object();
        var poster = new object();
        int lookups = 0;
        object? Recent(string path)
        {
            Assert.Equal("track", path);
            lookups++;
            return hasPoster ? poster : null;
        }

        var expected = hasPoster ? poster : cover;
        Assert.Same(expected, UpNextPoster.Select(false, "track", Recent, "track", cover));
        Assert.Null(UpNextPoster.Select(true, "track", Recent, "track", cover));
        Assert.Equal(1, lookups);
        Assert.Same(expected, UpNextPoster.Select(false, "track", Recent, "track", cover));
    }

    [Fact]
    public void AStaleOrUnboundCoverCannotFollowThePreviousTrack()
    {
        var stale = new object();
        Assert.Null(UpNextPoster.Select(false, "next", _ => null, "previous", stale));
        Assert.Null(UpNextPoster.Select(false, null, _ => stale, null, stale));
    }
}
