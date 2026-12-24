using System.Diagnostics.CodeAnalysis;

namespace OkPlayer.Core.InFocus;

/// <summary>A web page the viewer may open in the default browser. The address comes from a media server, and the
/// system would start a program for other schemes, so only plain <c>https://</c> addresses become one.</summary>
public sealed class ExternalLink
{
    private const int MaxLength = 2048;

    private ExternalLink(string name, Uri address) => (Name, Address) = (name, address);

    public string Name { get; }

    public Uri Address { get; }

    public static bool TryCreate(string? name, string? address, [NotNullWhen(true)] out ExternalLink? link)
    {
        link = null;
        if (string.IsNullOrEmpty(address) || address.Length > MaxLength)
            return false;
        // Uri quietly drops or rewrites these; then the page opened would not be the one that was checked.
        foreach (char c in address)
            if (char.IsControl(c) || char.IsWhiteSpace(c) || c is '\\' or '"')
                return false;
        if (!Uri.TryCreate(address, UriKind.Absolute, out var uri)
            || uri.Scheme != Uri.UriSchemeHttps || uri.Host.Length == 0 || uri.UserInfo.Length > 0)
            return false;
        link = new ExternalLink(string.IsNullOrWhiteSpace(name) ? uri.Host : name.Trim(), uri);
        return true;
    }

    /// <summary>Open the page. Call it only for an explicit click.</summary>
    /// <param name="open">Hands the address to the system.</param>
    /// <returns>False in a private session: then nothing is opened.</returns>
    public bool Open(bool privateSession, Action<string> open)
    {
        if (privateSession)
            return false;
        open(Address.AbsoluteUri);
        return true;
    }
}
