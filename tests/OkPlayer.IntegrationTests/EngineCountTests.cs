using OkPlayer.Mpv;

namespace OkPlayer.IntegrationTests;

/// <summary>It counts for the whole process, so nothing else may make an engine meanwhile.</summary>
[CollectionDefinition(Name, DisableParallelization = true)]
public sealed class EngineCount
{
    public const string Name = "engine count";
}

/// <summary>The player does not exit in the ordinary way over an engine that is still there (#1632).</summary>
[Trait("Category", "Integration")]
[Collection(EngineCount.Name)]
public sealed class EngineCountTests
{
    [Fact]
    public async Task AnEngine_IsCounted_UntilItIsDestroyed_AlsoWhenDisposeLeavesItAlone()
    {
        int before = MpvContext.Running;
        var plain = new MpvContext();
        plain.Initialize();
        Assert.Equal(before + 1, MpvContext.Running);
        plain.Dispose();
        plain.Dispose();
        Assert.Equal(before, MpvContext.Running);

        // Registering a protocol runs our code inside a counted call, which stands for a read that never returns.
        var stuck = new MpvContext();
        stuck.Initialize();
        using var inside = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        var call = Task.Run(() => stuck.AddStreamProtocol((_, _) =>
        {
            inside.Set();
            return release.Wait(TimeSpan.FromSeconds(60));
        }));
        Assert.True(inside.Wait(TimeSpan.FromSeconds(10)));
        await Task.Run(stuck.Dispose).WaitAsync(TimeSpan.FromSeconds(30)); // returns after 5 s, and says nothing
        Assert.Equal(before + 1, MpvContext.Running);
        release.Set();
        Assert.True(await call);
    }
}
