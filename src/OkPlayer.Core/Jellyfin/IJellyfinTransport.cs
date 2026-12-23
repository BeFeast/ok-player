using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>One Jellyfin session of the shared core. Tests put a script in its place.</summary>
public interface IJellyfinTransport : IDisposable
{
    /// <summary>Carry out one JSON action and wait for the server. Never log the request or the reply.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    JellyfinReply Request(string request);
}

/// <summary>The session inside <c>okp_ffi</c>.</summary>
public sealed class CoreJellyfinTransport : IJellyfinTransport
{
    private readonly JellyfinClient _client = new();

    public JellyfinReply Request(string request) => _client.Request(request);

    public void Dispose() => _client.Dispose();
}
