using System.Diagnostics;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The folder of a test, when the test is over.</summary>
internal static class TestFolder
{
    /// <summary>Delete it with what is in it. The core may still have a file open there for a moment, as after a write
    /// that was given up, and Windows does not delete such a file. So it is tried again until <paramref name="limit"/> is
    /// over.</summary>
    /// <param name="limit">Ten seconds unless a test says otherwise.</param>
    /// <exception cref="IOException">It is still there.</exception>
    /// <exception cref="UnauthorizedAccessException">It is still there.</exception>
    public static void Delete(string folder, TimeSpan? limit = null)
    {
        for (var clock = Stopwatch.StartNew(); ; Thread.Sleep(20))
        {
            try
            {
                Directory.Delete(folder, recursive: true);
                return;
            }
            catch (DirectoryNotFoundException) when (!Directory.Exists(folder))
            {
                return; // an attempt before this one got it after all
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException
                && clock.Elapsed < (limit ?? TimeSpan.FromSeconds(10)))
            {
            }
        }
    }
}
