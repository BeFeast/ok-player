using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Http;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core.Lyrics;

/// <summary>Asks LRCLIB for the lyrics of a song: first for exactly this recording, then a search. It sends the title,
/// artist, album and length, never the audio or the file name. The matching follows <c>okp-core</c>
/// (<c>lrclib.rs</c>).</summary>
internal sealed class LrcLibClient : IDisposable
{
    private const string Server = "https://lrclib.net";
    private const int MaxReplyBytes = 1024 * 1024;

    private readonly HttpClient _http;

    /// <param name="version">Of the app; LRCLIB asks its callers to say who they are.</param>
    /// <param name="handler">Test seam: replaces the network.</param>
    public LrcLibClient(string version, HttpMessageHandler? handler = null)
    {
        _http = new HttpClient(handler ?? new SocketsHttpHandler { UseCookies = false, MaxAutomaticRedirections = 3 })
        {
            Timeout = TimeSpan.FromSeconds(12),
            MaxResponseContentBufferSize = MaxReplyBytes,
        };
        _http.DefaultRequestHeaders.UserAgent.ParseAdd($"OkPlayer/{version} (https://github.com/BeFeast/ok-player)");
    }

    /// <exception cref="OperationCanceledException"><paramref name="cancel"/> was used.</exception>
    public async Task<LyricsResult> FindAsync(LyricsTrack track, CancellationToken cancel)
    {
        if (track.Title is not { } title)
            return LyricsResult.Missing;
        try
        {
            if (track.Artist is not null && track.Seconds > 0)
            {
                Record? exact = await GetAsync<Record>(
                    $"/api/get?artist_name={Escape(track.Artist)}&track_name={Escape(title)}" +
                    $"&album_name={Escape(track.Album ?? "")}&duration={track.Seconds}", cancel).ConfigureAwait(false);
                if (Read(exact) is { } found)
                    return found;
            }
            string query = track.Artist is null
                ? $"q={Escape(title)}" : $"artist_name={Escape(track.Artist)}&track_name={Escape(title)}";
            Record?[]? hits = await GetAsync<Record?[]>("/api/search?" + query, cancel).ConfigureAwait(false);
            return Read(Best(hits ?? [], track)) ?? LyricsResult.NotFound;
        }
        catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
        {
            return LyricsResult.TimedOut;
        }
        catch (Exception ex) when (ex is HttpRequestException or JsonException)
        {
            cancel.ThrowIfCancellationRequested();
            return LyricsResult.Failed;
        }
    }

    /// <returns>Null when LRCLIB says it has none.</returns>
    private async Task<T?> GetAsync<T>(string pathAndQuery, CancellationToken cancel) where T : class
    {
        using HttpResponseMessage reply = await _http.GetAsync(Server + pathAndQuery, cancel).ConfigureAwait(false);
        if (reply.StatusCode == HttpStatusCode.NotFound)
            return null;
        reply.EnsureSuccessStatusCode();
        return JsonSerializer.Deserialize<T>(await reply.Content.ReadAsByteArrayAsync(cancel).ConfigureAwait(false));
    }

    private static LyricsResult? Read(Record? record)
        => record is null ? null
            : record.Instrumental ? LyricsResult.Instrumental(LyricsOrigin.LrcLib)
            : LyricsResult.FromText(record.Synced?.Trim(), LyricsOrigin.LrcLib)
                ?? LyricsResult.FromText(record.Plain?.Trim(), LyricsOrigin.LrcLib);

    /// <summary>Lyrics with times before those without, then the closest title and artist, then the closest length. That
    /// a song is instrumental counts only when no hit has lyrics.</summary>
    private static Record? Best(IEnumerable<Record?> hits, LyricsTrack track)
    {
        Record? best = null;
        (bool HasLyrics, bool Synced, int Names, double Closeness) bestRank = default;
        foreach (Record? hit in hits)
        {
            if (hit is null)
                continue;
            bool synced = !hit.Instrumental && !string.IsNullOrWhiteSpace(hit.Synced);
            bool lyrics = synced || (!hit.Instrumental && !string.IsNullOrWhiteSpace(hit.Plain));
            if (!lyrics && !hit.Instrumental)
                continue;
            double away = hit.Duration is > 0 && track.Seconds > 0
                ? Math.Abs(hit.Duration.Value - track.Seconds) : double.MaxValue;
            var rank = (lyrics, synced, Alike(hit.Title, track.Title) + Alike(hit.Artist, track.Artist), -away);
            if (best is null || rank.CompareTo(bestRank) > 0)
                (best, bestRank) = (hit, rank);
        }
        return best;
    }

    private static int Alike(string? hit, string? wanted)
    {
        if (hit?.Trim() is not { Length: > 0 } name || wanted is null)
            return 0;
        if (name.Equals(wanted, StringComparison.OrdinalIgnoreCase))
            return 2;
        return name.Contains(wanted, StringComparison.OrdinalIgnoreCase)
            || wanted.Contains(name, StringComparison.OrdinalIgnoreCase) ? 1 : 0;
    }

    private static string Escape(string text) => Uri.EscapeDataString(text);

    public void Dispose() => _http.Dispose();

    private sealed record Record(
        [property: JsonPropertyName("trackName")] string? Title,
        [property: JsonPropertyName("artistName")] string? Artist,
        [property: JsonPropertyName("duration")] double? Duration,
        [property: JsonPropertyName("instrumental")] bool Instrumental,
        [property: JsonPropertyName("syncedLyrics")] string? Synced,
        [property: JsonPropertyName("plainLyrics")] string? Plain);
}
