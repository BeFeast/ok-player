namespace OkPlayer.Tests;

/// <summary>A file that another program holds for a moment, as Defender and the search indexer do.</summary>
internal static class BriefLock
{
    /// <summary>Let go of the file after a while. On a thread of its own: with many tests at once the thread pool is
    /// busy, and the file would stay held for longer than the code under test tries again.</summary>
    public static Task Release(FileStream held, int afterMilliseconds)
    {
        return Task.Factory.StartNew(() =>
        {
            Thread.Sleep(afterMilliseconds);
            held.Dispose();
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }
}
