namespace OkPlayer.Core.Ffi;

/// <summary>The start time in a page address (<c>okp_core::url_start</c>).</summary>
public static class UrlStart
{
    /// <summary>The second <c>t=</c>, <c>start=</c> or <c>#t=</c> asks for, or null without one that can be read.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe double? Of(string url)
    {
        fixed (byte* text = Utf8Text.Encode(url, nameof(url)))
        {
            OkpCore.EnsureLoaded();
            double seconds;
            return NativeMethods.okp_url_start_time(text, &seconds) ? seconds : null;
        }
    }
}
