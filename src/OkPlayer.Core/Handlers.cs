namespace OkPlayer.Core;

/// <summary>Raises an event whose handlers have nothing to do with each other.</summary>
public static class Handlers
{
    /// <summary>Call each of them, also when one before it fails.</summary>
    /// <param name="failed">Told of each failure.</param>
    public static void CallEach(Action? handlers, Action<Exception> failed)
    {
        foreach (Action handler in Delegate.EnumerateInvocationList(handlers))
        {
            try
            {
                handler();
            }
            catch (Exception e)
            {
                failed(e);
            }
        }
    }
}
