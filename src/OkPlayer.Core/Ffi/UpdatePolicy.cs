namespace OkPlayer.Core.Ffi;

/// <summary>When the shells look for updates (<c>okp_core::signed_update_state</c>).</summary>
public static class UpdatePolicy
{
    /// <summary>Time between periodic checks.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static TimeSpan CheckInterval
    {
        get
        {
            OkpCore.EnsureLoaded();
            return TimeSpan.FromSeconds(NativeMethods.okp_update_interval_seconds());
        }
    }

    /// <summary>Minimum time between two automatic checks, whatever triggered them.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static TimeSpan AutomaticCheckThrottle
    {
        get
        {
            OkpCore.EnsureLoaded();
            return TimeSpan.FromSeconds(NativeMethods.okp_update_throttle_seconds());
        }
    }
}
