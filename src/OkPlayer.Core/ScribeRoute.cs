using System;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Sockets;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>
/// Which Scribe server the player sends to. The same small <c>scribe-lan.json</c> the Linux shell keeps
/// (okp-core <c>scribe_route</c>): the HTTPS origin and, for a server that trusts its own network, the private
/// address it was reached at. An access token is never part of it.
/// </summary>
public sealed record ScribeRoute(
    [property: JsonPropertyName("server")] string Server,
    [property: JsonPropertyName("ip")] string Ip = "")
{
    public const string FileName = "scribe-lan.json";
    private const long MaxFileBytes = 2048;

    /// <summary>The remembered server, or null when there is no usable file in <paramref name="directory"/>.</summary>
    public static ScribeRoute? Load(string directory)
    {
        try
        {
            var file = new FileInfo(Path.Combine(directory, FileName));
            if (!file.Exists || file.LinkTarget is not null || file.Length > MaxFileBytes)
                return null;
            ScribeRoute? route = JsonSerializer.Deserialize<ScribeRoute>(File.ReadAllText(file.FullName));
            return route?.Server is { } server && ScribeClient.IsOrigin(server)
                ? route with { Ip = route.Ip ?? "" }
                : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException
                                       or NotSupportedException or System.Security.SecurityException)
        {
            return null;
        }
    }

    /// <summary>Remember this server. Throws when the file cannot be written, so Settings can say so.</summary>
    public void Save(string directory)
    {
        Directory.CreateDirectory(directory);
        string path = Path.Combine(directory, FileName);
        string staged = $"{path}.{Guid.NewGuid():N}.tmp";
        try
        {
            File.WriteAllText(staged, JsonSerializer.Serialize(this));
            File.Move(staged, path, overwrite: true);
        }
        finally
        {
            File.Delete(staged); // a no-op after the move
        }
    }

    /// <summary>Forget the server.</summary>
    public static void Forget(string directory)
    {
        string path = Path.Combine(directory, FileName);
        if (File.Exists(path))
            File.Delete(path);
    }

    /// <summary>What the user typed as an HTTPS origin: <c>scribe.example.org</c> and a pasted page of the server
    /// both name the server. Anything else comes back as typed, so the client refuses it with its own message;
    /// plain HTTP is never upgraded.</summary>
    public static string ServerOrigin(string typed)
    {
        const string Https = "https://";
        typed = typed.Trim();
        string address = typed.Contains("://", StringComparison.Ordinal) ? typed : Https + typed;
        if (!address.StartsWith(Https, StringComparison.OrdinalIgnoreCase))
            return typed;
        string rest = address[Https.Length..];
        int end = rest.IndexOfAny(['/', '?', '#']);
        string authority = end < 0 ? rest : rest[..end];
        return authority.Length == 0 ? typed : Https + authority;
    }

    /// <summary>The private address to pin for a request without a token, or null when the server is not on a
    /// private network. The remembered address stands in only when the name does not resolve at all.</summary>
    public async Task<IPAddress?> TrustedIpAsync(
        CancellationToken ct = default, Func<string, CancellationToken, Task<IPAddress[]>>? resolve = null)
    {
        if (!Uri.TryCreate(Server, UriKind.Absolute, out Uri? uri))
            return null;
        IPAddress[] addresses;
        try
        {
            addresses = IPAddress.TryParse(uri.Host, out IPAddress? literal)
                ? [literal]
                : await (resolve ?? Dns.GetHostAddressesAsync)(uri.IdnHost, ct).ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is SocketException or ArgumentException)
        {
            return IPAddress.TryParse(Ip, out IPAddress? saved) && IsPrivate(saved) ? saved : null;
        }
        return addresses.FirstOrDefault(IsPrivate);
    }

    /// <summary>An RFC 1918 address. Loopback, link-local and IPv6 do not count.</summary>
    public static bool IsPrivate(IPAddress address)
    {
        if (address.AddressFamily != AddressFamily.InterNetwork)
            return false;
        byte[] b = address.GetAddressBytes();
        return b[0] == 10 || (b[0] == 172 && b[1] is >= 16 and <= 31) || (b[0] == 192 && b[1] == 168);
    }
}
