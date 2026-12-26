namespace OkPlayer.Core.Jellyfin;

/// <summary>Does one thing after another, in the order they come, on a thread of its own. It needs none of the thread pool,
/// which can be busy just when the player closes. The thread is there only while there is something to do.</summary>
internal sealed class SerialWorker(string name)
{
    private readonly Queue<Action> _work = new();
    private bool _runs;

    /// <param name="work">Must not throw.</param>
    public void Post(Action work)
    {
        lock (_work)
        {
            _work.Enqueue(work);
            if (_runs)
                return;
            _runs = true;
        }
        new Thread(Run) { IsBackground = true, Name = name }.UnsafeStart();
    }

    private void Run()
    {
        while (true)
        {
            Action? next;
            lock (_work)
            {
                if (!_work.TryDequeue(out next))
                {
                    _runs = false;
                    return;
                }
            }
            next();
        }
    }
}
