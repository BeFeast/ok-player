using System.Text.Json;
using System.Text.Json.Nodes;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Core.InFocus;

/// <summary>A film of the same library that the server considers close.</summary>
/// <param name="Video">What to play, or null when the server did not say enough for that.</param>
public sealed record SimilarFilm(string Title, long? Year, JellyfinVideo? Video = null);

/// <summary>What the server knows about the whole film, beyond its cast.</summary>
/// <param name="Community">Out of 10.</param>
/// <param name="Critic">Percent.</param>
public sealed record FilmPage(
    string? Overview, string? Director, string? Certificate, double? Community, double? Critic,
    IReadOnlyList<string> Studios, IReadOnlyList<ExternalLink> Trailers, IReadOnlyList<ExternalLink> Links,
    IReadOnlyList<SimilarFilm> Similar)
{
    /// <summary>Director, certificate, ratings and studios in one line.</summary>
    public string Facts
    {
        get
        {
            var facts = new List<string>();
            if (Director is { } director)
                facts.Add($"Directed by {director}");
            if (Certificate is { } certificate)
                facts.Add(certificate);
            if (Community is { } community)
                facts.Add(string.Create(System.Globalization.CultureInfo.InvariantCulture, $"{community:0.0}/10"));
            if (Critic is { } critic)
                facts.Add(string.Create(System.Globalization.CultureInfo.InvariantCulture, $"Critics {critic:0}%"));
            facts.AddRange(Studios);
            return string.Join(" \u00B7 ", facts);
        }
    }
}

/// <summary>Supplies the film page of the stream that is playing. <see cref="JellyfinQueue"/> implements it, because
/// only it knows which title a stream belongs to.</summary>
public interface IFilmPageSource
{
    /// <returns>Null when nothing is known about the film.</returns>
    Task<FilmPage?> ReadAsync(string location, CancellationToken cancel);
}

/// <summary>Reads a film page from the <c>details</c> and <c>similar</c> actions of <c>okp_core::jellyfin</c>.</summary>
public static class FilmPageReader
{
    /// <param name="ask">Sends one request to the signed-in session. It has to stay off the UI thread.</param>
    /// <param name="item">The id of a title the session has listed.</param>
    /// <param name="overview">The description that came with the listed title; a film page has none.</param>
    /// <returns>Null when the server does not describe the film. Similar films are optional.</returns>
    public static async Task<FilmPage?> ReadAsync(
        Func<string, CancellationToken, Task<JellyfinReply>> ask, string item, string? overview, CancellationToken cancel)
    {
        cancel.ThrowIfCancellationRequested();
        JellyfinReply details = await ask(Request("details", item), cancel);
        cancel.ThrowIfCancellationRequested();
        if (details.Error is not null)
            return null;
        JellyfinReply similar = await ask(Request("similar", item), cancel);
        cancel.ThrowIfCancellationRequested();
        return Read(details.Body, similar.Error is null ? similar.Body : default, overview);
    }

    /// <summary>Project the two replies. What is missing or malformed is left out.</summary>
    internal static FilmPage? Read(JsonElement details, JsonElement similar, string? overview)
    {
        if (Get(details, "details") is not { ValueKind: JsonValueKind.Object } page)
            return null;
        return new FilmPage(
            Clean(overview), Text(page, "director"), Text(page, "certificate"),
            Number(page, "community", 10), Number(page, "critic", 100),
            [.. Rows(page, "studios").Select(AsText).OfType<string>()],
            Links(page, "trailers", "Trailer"), Links(page, "links", null),
            [.. Rows(similar, "items").Select(row => Text(row, "title") is { } title
                ? new SimilarFilm(title, Year(row), Video(row)) : null).OfType<SimilarFilm>()]);
    }

    private static string Request(string action, string item) =>
        new JsonObject { ["action"] = action, ["id"] = item }.ToJsonString();

    private static List<ExternalLink> Links(JsonElement page, string key, string? unnamed)
    {
        var links = new List<ExternalLink>();
        foreach (var row in Rows(page, key))
            if (ExternalLink.TryCreate(Text(row, "name") ?? unnamed, Text(row, "url"), out var link))
                links.Add(link);
        return links;
    }

    private static JsonElement? Get(JsonElement row, string key) =>
        row.ValueKind == JsonValueKind.Object && row.TryGetProperty(key, out var value) ? value : null;

    private static IEnumerable<JsonElement> Rows(JsonElement row, string key) =>
        Get(row, key) is { ValueKind: JsonValueKind.Array } rows ? rows.EnumerateArray() : [];

    private static string? Text(JsonElement row, string key) => Get(row, key) is { } value ? AsText(value) : null;

    private static string? AsText(JsonElement value) =>
        value.ValueKind == JsonValueKind.String ? Clean(value.GetString()) : null;

    private static string? Clean(string? text) => string.IsNullOrWhiteSpace(text) ? null : text.Trim();

    private static double? Number(JsonElement row, string key, double max) =>
        Get(row, key) is { ValueKind: JsonValueKind.Number } value && value.TryGetDouble(out double number)
        && number >= 0 && number <= max ? number : null;

    private static JellyfinVideo? Video(JsonElement row)
    {
        try { return row.Deserialize(JellyfinContract.Default.JellyfinVideo) is { Id.Length: > 0 } video ? video : null; }
        catch (JsonException) { return null; }
    }

    private static long? Year(JsonElement row) =>
        Get(row, "year") is { ValueKind: JsonValueKind.Number } value && value.TryGetInt64(out long year) && year > 0
            ? year : null;
}
