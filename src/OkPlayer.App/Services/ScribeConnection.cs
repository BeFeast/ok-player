using System;
using System.IO;
using System.Net;
using System.Threading;
using System.Threading.Tasks;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>The Scribe server from Settings and how to reach it. The server is remembered on disk; the access
/// token lives in this process only and is gone when OK Player closes. UI thread only.</summary>
internal static class ScribeConnection
{
    private static readonly string ConfigDirectory = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OkPlayer");

    private static ScribeRoute? _route = ScribeRoute.Load(ConfigDirectory);
    private static string _token = "";

    /// <summary>Raised after Settings changed the server or the token.</summary>
    public static event Action? Changed;

    /// <summary>The remembered server origin, or an empty string when none is set.</summary>
    public static string Server => _route?.Server ?? "";

    public static bool HasToken => _token.Length > 0;

    /// <summary>Use this server from now on. A blank token keeps the one entered for the same server.
    /// Throws <see cref="ScribeException"/> for an unusable address and an IO error when it cannot be saved.</summary>
    public static void Configure(string typedServer, string token)
    {
        string server = ScribeRoute.ServerOrigin(typedServer);
        if (!ScribeClient.IsOrigin(server))
            throw new ScribeException(ScribeClient.ServerMessage);
        bool same = string.Equals(server, Server, StringComparison.OrdinalIgnoreCase);
        var route = new ScribeRoute(server, same ? _route!.Ip : "");
        route.Save(ConfigDirectory);
        _route = route;
        if (token.Trim() is { Length: > 0 } entered)
            _token = entered;
        else if (!same)
            _token = ""; // a token belongs to one server
        Changed?.Invoke();
    }

    /// <summary>Remove the server and the token.</summary>
    public static void Forget()
    {
        ScribeRoute.Forget(ConfigDirectory);
        _route = null;
        _token = "";
        Changed?.Invoke();
    }

    /// <summary>A client for the current server. Without a token the server must be on a private network.</summary>
    public static async Task<ScribeClient> ConnectAsync(CancellationToken ct)
    {
        if (_route is not { } route)
            throw new ScribeException("Set your Scribe server in Settings first.");
        string token = _token;
        IPAddress? trusted = token.Length > 0 ? null : await Task.Run(() => route.TrustedIpAsync(ct), ct);
        return new ScribeClient(route.Server, token, trusted);
    }

    /// <summary>After an accepted upload: keep the private address, so the server is found when its name does not
    /// resolve.</summary>
    public static async Task RememberAddressAsync()
    {
        if (_route is not { } route || HasToken)
            return;
        try
        {
            string ip = (await Task.Run(() => route.TrustedIpAsync()))?.ToString() ?? "";
            if (ip == route.Ip || !ReferenceEquals(route, _route))
                return;
            _route = route with { Ip = ip };
            _route.Save(ConfigDirectory);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            Log.Step("scribe: could not remember the server address");
        }
    }
}
