namespace OkPlayer.App;

/// <summary>Stream URLs may contain credentials in every component except the host.</summary>
internal static class PlayerText
{
    public static string Title(string? text)
    {
        if (text is null) return string.Empty;
        if (!text.Contains("://", StringComparison.Ordinal)) return text;
        return Uri.TryCreate(text, UriKind.Absolute, out var uri) && uri.Host.Length > 0
            ? uri.Host : "Stream";
    }

    public static string SourceName(string pathOrUrl)
        => pathOrUrl.Contains("://", StringComparison.Ordinal) ? Title(pathOrUrl) : Path.GetFileName(pathOrUrl);
}
