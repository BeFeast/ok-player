using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>One Jellyfin session of the shared core. Tests put a script in its place.</summary>
public interface IJellyfinTransport : IDisposable
{
    /// <summary>Carry out one JSON action and wait for the server. Never log the request or the reply.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    JellyfinReply Request(string request);

    /// <summary>What the core can do with an action before the ones that wait for the server; see
    /// <see cref="JellyfinClient.Ahead"/>. May overlap <see cref="Request"/>.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    JellyfinReply? Ahead(string request);

    /// <summary>Never report to the server what plays now, not even in a request that runs. Does not wait.</summary>
    void CancelReports();
}

/// <summary>The session inside <c>okp_ffi</c>.</summary>
public sealed class CoreJellyfinTransport : IJellyfinTransport
{
    private readonly JellyfinClient _client = new();

    public JellyfinReply Request(string request) => _client.Request(request);

    public JellyfinReply? Ahead(string request) => _client.Ahead(request);

    public void CancelReports() => _client.CancelReports();

    public void Dispose() => _client.Dispose();
}
