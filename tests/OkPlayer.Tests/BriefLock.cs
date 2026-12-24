namespace OkPlayer.Tests;

/// <summary>A file that another program holds for a moment, as Defender and the search indexer do.</summary>
internal static class BriefLock
{
    /// <summary>Let go of the file after a while. On a thread of its own: with many tests at once the thread pool is
    /// busy, and the file would stay held for longer than the code under test tries again.</summary>
    /// <param name="taken">Where the new text is written first. It is in the way as a folder until then: outside Windows a
    /// file can be replaced while another program holds it.</param>
    public static Task Release(FileStream held, int afterMilliseconds, string? taken = null)
    {
        if (OperatingSystem.IsWindows())
            taken = null; // the held file itself is in the way there, and that is what has to be tried
        if (taken is not null)
            Directory.CreateDirectory(taken);
        return Task.Factory.StartNew(() =>
        {
            Thread.Sleep(afterMilliseconds);
            held.Dispose();
            if (taken is not null)
                Directory.Delete(taken);
        }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);
    }
}
