using System;
using System.IO;
using System.Threading;

namespace OkPlayer.Core;

/// <summary>A file that a job is making. The job removes it when it is called off, but as the player closes it may not get a
/// thread for that in time. Then the closing thread removes it itself.</summary>
public sealed class UnfinishedFile
{
    private readonly object _lock = new();
    private string? _path;
    private bool _closed;

    /// <summary>The job is about to make this file.</summary>
    /// <exception cref="OperationCanceledException">The player closes: nothing is begun any more.</exception>
    internal void Begins(string path)
    {
        lock (_lock)
        {
            if (_closed)
                throw new OperationCanceledException();
            _path = path;
        }
    }

    /// <summary>The player closes, and the job has been called off. Remove the file, trying again for as long as a program that
    /// has just been ended holds it. Needs no thread but this one.</summary>
    /// <returns>False when it is still there.</returns>
    public bool RemoveAtClose(TimeSpan limit)
    {
        string? path;
        lock (_lock)
            (_closed, path) = (true, _path);
        for (long end = Environment.TickCount64 + (long)limit.TotalMilliseconds; path is not null; Thread.Sleep(20))
        {
            try
            {
                File.Delete(path); // no error when it is not there: the job was faster, or it is done and has its name
                break;
            }
            catch (DirectoryNotFoundException) { break; }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                if (Environment.TickCount64 >= end)
                    return false;
            }
        }
        return true;
    }
}
