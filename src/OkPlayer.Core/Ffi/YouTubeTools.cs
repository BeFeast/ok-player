using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>The programs the player keeps up to date by itself. Null means that there is no such copy: use the one
/// from the installer.</summary>
/// <param name="Updating">Releases are being looked for or installed.</param>
public sealed record YouTubeToolPaths(string? YtDlp, string? Deno, bool Updating);

/// <summary>
/// The player's own yt-dlp and Deno (<c>okp_core::managed_tools</c>). The shared core looks for releases, checks
/// what it downloads and says which copy to use. Nothing here waits for the network, and a failure of any kind only
/// means that there is no such copy. Safe to call from any thread.
/// </summary>
/// <param name="dataDirectory">The absolute directory that holds <c>tools</c>.</param>
/// <param name="automatic">Asked at every call: whether the viewer lets the player look for updates by itself. While
/// it says no, nothing is downloaded and only the programs from the installer are used, so that a copy that is no
/// longer kept up to date never comes before the newer one of the next installer.</param>
/// <param name="log">Told once why the core cannot be used.</param>
/// <param name="source">A folder with release files instead of the official releases, for tests.</param>
public sealed class YouTubeTools(
    string dataDirectory, Func<bool> automatic, Action<string> log, string? source = null)
{
    private int _unusable;

    /// <summary>The copies as they are now, or null when only the bundled programs may be used.</summary>
    public YouTubeToolPaths? Paths() => Ask(check: false, refused: false);

    /// <summary>Look for releases in the background, if a look is due and the viewer allows it.</summary>
    /// <param name="refused">YouTube has just refused a lookup, which may mean that yt-dlp is out of date: a look is
    /// due sooner.</param>
    public void Check(bool refused = false) => Ask(check: true, refused);

    private unsafe YouTubeToolPaths? Ask(bool check, bool refused)
    {
        if (!automatic() || Volatile.Read(ref _unusable) != 0)
            return null;
        try
        {
            OkpCore.EnsureLoaded();
            var request = CoreJson.Encode(new YouTubeToolsRequest(dataDirectory, check, refused, source),
                YouTubeToolsJson.Default.YouTubeToolsRequest, nameof(dataDirectory));
            fixed (byte* json = request)
            {
                using var reply = NativeMethods.okp_youtube_tools_request(json);
                return CoreJson.Decode(reply.Read(), YouTubeToolsJson.Default.YouTubeToolPaths);
            }
        }
        catch (Exception e) when (
            e is OkpCoreException or ArgumentException or DllNotFoundException or EntryPointNotFoundException)
        {
            if (Interlocked.Exchange(ref _unusable, 1) == 0)
                log($"youtube tools: only the bundled ones ({e.GetType().Name})");
            return null;
        }
    }
}

internal sealed record YouTubeToolsRequest(string DataDir, bool Check, bool Refused, string? Source);

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(StrictStringConverter)])]
[JsonSerializable(typeof(YouTubeToolsRequest))]
[JsonSerializable(typeof(YouTubeToolPaths))]
internal sealed partial class YouTubeToolsJson : JsonSerializerContext;
