namespace OkPlayer.Mpv;

/// <summary>
/// Counts the calls into the engine that are under way, so that it is not destroyed under one of them. They do not wait for
/// each other: libmpv takes calls from any number of threads, and one that waits for the player core, such as reading a
/// property, must not hold up the UI thread, for which the core itself may be waiting. Only <see cref="Close"/> waits.
/// </summary>
internal sealed class NativeCalls
{
    private readonly object _lock = new(); // held for the count alone, never during a call
    private int _running;
    private bool _closed;

    /// <summary>A call begins. When this is true, <see cref="Exit"/> has to follow it, whatever happens in between.</summary>
    /// <returns>False once the engine closes: it must not be called any more.</returns>
    public bool TryEnter()
    {
        lock (_lock)
        {
            if (_closed)
                return false;
            _running++;
            return true;
        }
    }

    public void Exit()
    {
        lock (_lock)
        {
            if (--_running == 0)
                Monitor.PulseAll(_lock);
        }
    }

    /// <summary>Let no further call begin, and wait for those that have.</summary>
    /// <returns>False when one is still under way after <paramref name="patience"/>.</returns>
    public bool Close(TimeSpan patience)
    {
        long end = Environment.TickCount64 + (long)patience.TotalMilliseconds;
        lock (_lock)
        {
            _closed = true;
            while (_running > 0)
            {
                long left = end - Environment.TickCount64;
                if (left <= 0)
                    return false;
                Monitor.Wait(_lock, TimeSpan.FromMilliseconds(left));
            }
            return true;
        }
    }
}
