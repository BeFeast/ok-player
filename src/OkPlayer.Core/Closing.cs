namespace OkPlayer.Core;

/// <summary>Work that ends with the player, on threads of its own. The window waits for it, but not for ever: the process ends
/// after it anyhow, and takes along what is still under way.</summary>
public static class ClosingWork
{
    /// <summary>Do all of it at once.</summary>
    /// <param name="limit">For all of it together.</param>
    /// <param name="log">Told who did not make it, or failed.</param>
    /// <returns>Whether all of it is done.</returns>
    public static bool Finish(TimeSpan limit, Action<string> log, params (string Name, Action Work)[] work)
    {
        var running = work.Select(part => (part.Name, Task: Task.Factory.StartNew(
            part.Work, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default))).ToArray();
        // WhenAny does not throw what went wrong in one of them.
        Task.WhenAny(Task.WhenAll(running.Select(part => part.Task)), Task.Delay(limit)).GetAwaiter().GetResult();
        foreach (var (name, task) in running)
        {
            if (!task.IsCompleted)
                log($"close: {name} did not end within {limit.TotalSeconds:0.#} s, and is left alone");
            else if (task.Exception?.InnerException is { } problem)
                log($"close: {name} failed ({problem.GetType().Name})");
        }
        return running.All(part => part.Task.IsCompletedSuccessfully);
    }
}

/// <summary>
/// How the process ends once the last window has closed: as every program does, or at once when something in it was left
/// alone. An ordinary exit lets every library say goodbye, and one whose threads were stopped in the middle of something may
/// wait there for ever.
/// </summary>
/// <param name="engines">How many video engines are still there. One can be left alone without anybody saying so.</param>
/// <param name="exit">The ordinary way.</param>
/// <param name="kill">At once. Everything the viewer has must be saved by then.</param>
public sealed class ProcessEnd(Func<int> engines, Action exit, Action kill)
{
    private volatile bool _leftAlone;

    /// <summary><see cref="ClosingWork.Finish"/> of the last things. Who does not make it changes how the process ends.</summary>
    public void Finish(TimeSpan limit, Action<string> log, params (string Name, Action Work)[] work)
    {
        if (!ClosingWork.Finish(limit, log, work))
            _leftAlone = true;
    }

    public void Now() => (_leftAlone || engines() > 0 ? kill : exit)();
}

/// <summary>
/// Stands by while the UI thread does something at the close that cannot be given a limit, such as taking the video engine
/// apart: that has to happen on the UI thread, and libmpv may wait there for a file that a dead network share never delivers.
/// When it takes too long, what the viewer has is saved from here and the process ends under it. Dispose it when it is done.
/// </summary>
public sealed class CloseGuard : IDisposable
{
    private const int Watching = 0, Done = 1, GaveUp = 2;

    private readonly ManualResetEventSlim _done = new();
    private int _state = Watching;

    /// <param name="what">For the log.</param>
    /// <param name="save">Everything that still has to be saved. Runs on another thread while the UI thread is stuck, so it
    /// must not need that one, and it limits itself.</param>
    /// <param name="end">Ends the process.</param>
    public CloseGuard(string what, TimeSpan limit, Action<string> log, Action save, Action end)
    {
        new Thread(() =>
        {
            if (_done.Wait(limit) || Interlocked.CompareExchange(ref _state, GaveUp, Watching) != Watching)
                return;
            log($"close: {what} did not end within {limit.TotalSeconds:0.#} s; saving the rest and ending the process");
            try { save(); }
            catch (Exception e) { log($"close: saving the rest failed ({e.GetType().Name})"); }
            finally { end(); }
        }) { IsBackground = true, Name = "close-guard" }.Start();
    }

    /// <summary>It is done. Does not return when that came too late: the process is ending, and nothing may be done twice.</summary>
    public void Dispose()
    {
        if (Interlocked.CompareExchange(ref _state, Done, Watching) == GaveUp)
            Thread.Sleep(Timeout.Infinite);
        _done.Set();
    }
}
