using System.Diagnostics;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Tests that measure the whole process run with nothing beside them.</summary>
[CollectionDefinition(Name, DisableParallelization = true)]
public sealed class MeasuresMemory
{
    public const string Name = "Measures memory";
}

internal static class NativeMemory
{
    private const int Rounds = 100;

    /// <summary>Repeat a step that makes the core allocate at least 1 MiB. Leaking it would grow the process
    /// by 100 MiB; the limit is half of that.</summary>
    public static void AssertNoLeak(Action step)
    {
        for (var i = 0; i < 20; i++)
            step();
        var before = ResidentBytes();
        for (var i = 0; i < Rounds; i++)
            step();
        var growth = ResidentBytes() - before;

        Assert.True(growth < 50L << 20, $"The process grew by {growth >> 20} MiB in {Rounds} rounds.");
    }

    private static long ResidentBytes()
    {
        // What the runtime itself allocated for the steps must not count, so make it give that back.
        GC.Collect(GC.MaxGeneration, GCCollectionMode.Aggressive, blocking: true, compacting: true);
        using var process = Process.GetCurrentProcess();
        return process.WorkingSet64;
    }
}
