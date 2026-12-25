using System.Collections.Concurrent;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>One thread that runs everything posted to it, like the thread of a window.</summary>
internal sealed class Ui : SynchronizationContext
{
    private readonly BlockingCollection<(SendOrPostCallback, object?)> _queue = [];

    public override void Post(SendOrPostCallback d, object? state)
    {
        try
        {
            _queue.Add((d, state));
        }
        catch (InvalidOperationException)
        {
            // The test is over, perhaps because it failed. The window is gone and nobody listens.
        }
    }

    public static Task RunAsync(Func<Task> action)
    {
        var done = new TaskCompletionSource();
        var thread = new Thread(() =>
        {
            var ui = new Ui();
            SetSynchronizationContext(ui);
            Task task = action();
            task.ContinueWith(_ => ui._queue.CompleteAdding(), TaskScheduler.Default);
            foreach (var (callback, state) in ui._queue.GetConsumingEnumerable())
                callback(state);
            if (task.IsFaulted)
                done.SetException(task.Exception!.InnerExceptions);
            else if (task.IsCanceled)
                done.SetCanceled(); // the test did not reach its end
            else
                done.SetResult();
        }) { IsBackground = true };
        thread.Start();
        return done.Task.WaitAsync(TimeSpan.FromSeconds(60));
    }
}
