using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public class ReferenceFilmTests
{
    [Fact]
    public void Scenes_follow_the_time_and_the_soundtrack()
    {
        var scene = ReferenceFilm.SceneAt(31, originalAudio: true);
        Assert.NotNull(scene);
        Assert.Equal(["Vanja Rukavina · Thom", "Denise Rebergen · Celia"], scene.Visible);
        Assert.Null(scene.Music);
        Assert.NotNull(scene.Fact);
        Assert.NotNull(scene.Source);

        var credits = ReferenceFilm.SceneAt(603, originalAudio: true);
        Assert.Equal("End credits · Joram Letwory", credits?.Music);
        Assert.Empty(credits!.Visible);
        Assert.Null(ReferenceFilm.SceneAt(603, originalAudio: false));

        Assert.Null(ReferenceFilm.SceneAt(0, originalAudio: true));
        Assert.Null(ReferenceFilm.SceneAt(double.NaN, originalAudio: true));
    }

    [Fact]
    public void Another_file_is_not_the_reference_film()
    {
        Assert.Null(ReferenceFilm.Identify(typeof(ReferenceFilmTests).Assembly.Location));
        Assert.Null(ReferenceFilm.Identify("/missing/фильм.mov"));
        Assert.Throws<ArgumentException>("path", () => ReferenceFilm.Identify("a\0b"));
    }
}
