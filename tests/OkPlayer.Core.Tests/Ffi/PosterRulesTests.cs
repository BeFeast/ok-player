using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The rules for posters come from the shared core, with or without its engine.</summary>
public class PosterRulesTests
{
    private readonly PosterRules _rules = new();

    [Fact]
    public void Where_to_look_in_a_film()
    {
        Assert.Equal([150, 250, 380, 500, 620, 750, 820], _rules.Offsets(1000).Select(at => Math.Round(at, 6)));
        Assert.All(_rules.Offsets(4), at => Assert.InRange(at, 0.6, 3.9)); // a short clip is not left
        Assert.Single(_rules.Offsets(null));
    }

    [Theory]
    [InlineData(0, PosterLight.Black)]
    [InlineData(21.9, PosterLight.Black)]
    [InlineData(22, PosterLight.Usable)]
    [InlineData(47.9, PosterLight.Usable)]
    [InlineData(48, PosterLight.Lit)]
    [InlineData(double.NaN, PosterLight.Black)]
    public void What_is_too_dark(double luma, PosterLight light) => Assert.Equal(light, _rules.Judge(luma));

    [Fact]
    public void A_playback_is_looked_at_a_few_times_and_only_until_a_lit_frame_is_kept()
    {
        using (var dark = _rules.Sampler())
        {
            Assert.True(dark.Begin(0, 0));
            Assert.False(dark.Begin(0, 0)); // paused
            Assert.False(dark.IsBetter(10));
            Assert.InRange(Enumerable.Range(1, 3600).Count(second => dark.Begin(second, 0)), 1, 10);
        }
        using var lit = _rules.Sampler();
        Assert.True(lit.Begin(0, 600));
        Assert.True(lit.IsBetter(30));
        lit.Keep(30);
        Assert.True(lit.Begin(60, 600));
        Assert.False(lit.IsBetter(25));
        lit.Keep(90);
        Assert.False(lit.Begin(500, 600));
    }
}
