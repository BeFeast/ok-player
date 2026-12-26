using System;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>A failure the user can read. The message never carries a token, a path or the server's reply.</summary>
public sealed class ScribeException(string message) : Exception(message);

/// <summary>A Scribe job. <see cref="TranscriptId"/> is set only once this upload has its own transcript.</summary>
public sealed record ScribeJob(long Id, string Status, long? TranscriptId);

/// <summary>
/// The Scribe requests of the player: upload one audio file, ask about its job. It follows the contract of
/// okp-core <c>subtitle_services</c>: HTTPS origins only, no redirects, no cookies, and either a bearer token or
/// a server on a private network that confirms it trusts that network before anything is sent.
/// </summary>
public sealed class ScribeClient : IDisposable
{
    public const string ServerMessage =
        "Enter the HTTPS address of your Scribe server, without a path or credentials.";
    public const string TokenMessage = "Enter a Scribe access token for this server.";
    public const string UnreachableMessage = "Could not reach Scribe. Check the server and connection.";
    public const string UncertainMessage =
        "The connection was lost after the audio was sent. Check the Scribe library before sending it again.";
    public const string CanceledAfterSendMessage =
        "Sending was canceled after the audio was already uploaded. Check the Scribe library before sending it again.";
    public const string BadReplyMessage = "Unexpected Scribe response. Check your server address.";
    public const string UntrustedMessage =
        "Scribe did not confirm trusted network access. Check your network or use a token.";
    public const string AudioMessage = "Could not read the extracted audio.";
    public const string TooLargeMessage = "The audio of this file is too large for Scribe.";

    public const long MaxAudioBytes = 256L * 1024 * 1024;
    private const int MaxReplyBytes = 8 * 1024 * 1024;
    private const int MaxIdentityBytes = 16 * 1024;
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(8);
    private static readonly TimeSpan RequestTimeout = TimeSpan.FromSeconds(25);
    private static readonly TimeSpan UploadTimeout = TimeSpan.FromMinutes(30);
    private static readonly string[] Statuses =
        ["queued", "downloading", "transcribing", "summarizing", "archiving", "done", "failed"];

    private readonly HttpClient _http;
    private readonly AuthenticationHeaderValue? _auth;

    /// <param name="server">The HTTPS origin of the server.</param>
    /// <param name="token">A bearer token, or empty to rely on <paramref name="trustedIp"/>.</param>
    /// <param name="trustedIp">The private address to connect to when there is no token.</param>
    /// <param name="handler">Test seam: replaces the network.</param>
    public ScribeClient(string server, string token, IPAddress? trustedIp, HttpMessageHandler? handler = null)
    {
        Origin = server.Trim().TrimEnd('/');
        if (!IsOrigin(Origin))
            throw new ScribeException(ServerMessage);

        token = token.Trim();
        if (token.Length > 0)
        {
            if (token.Length > 16_384 || token.Any(c => c is <= ' ' or > '~'))
                throw new ScribeException(TokenMessage);
            _auth = new AuthenticationHeaderValue("Bearer", token);
            trustedIp = null;
        }
        else if (trustedIp is null || !ScribeRoute.IsPrivate(trustedIp) || new Uri(Origin).IsLoopback)
        {
            throw new ScribeException(TokenMessage);
        }
        _http = new HttpClient(handler ?? CreateHandler(trustedIp)) { Timeout = Timeout.InfiniteTimeSpan };
    }

    /// <summary>The server, as <c>https://host[:port]</c>.</summary>
    public string Origin { get; }

    /// <summary>True when the audio was already handed to the server before failure or cancel, so Scribe may have
    /// accepted the job and the user should check the library before sending again.</summary>
    public static bool IsUncertainOutcome(string message)
        => message is UncertainMessage or CanceledAfterSendMessage;

    /// <summary>The page of a transcript in the Scribe library.</summary>
    public string TranscriptUrl(long id) => FormattableString.Invariant($"{Origin}/#/transcript/{id}");

    /// <summary>True for a bare HTTPS origin: no path, query, fragment or credentials.</summary>
    public static bool IsOrigin(string server)
        => server.StartsWith("https://", StringComparison.OrdinalIgnoreCase)
           && server.AsSpan("https://".Length).IndexOfAny("/\\@?#% ") < 0
           && Uri.TryCreate(server, UriKind.Absolute, out Uri? uri)
           && uri.Host.Length > 0
           && uri.Port > 0;

    /// <summary>Redirects could carry the token or the audio to another host, and a proxy would resolve the name
    /// itself, past the pinned private address.</summary>
    internal static SocketsHttpHandler CreateHandler(IPAddress? pinned)
    {
        var handler = new SocketsHttpHandler
        {
            AllowAutoRedirect = false,
            UseCookies = false,
            ConnectTimeout = ConnectTimeout,
        };
        if (pinned is null)
            return handler;
        handler.UseProxy = false;
        // Only the socket is pinned: the Host header, SNI and the certificate check keep the server's name.
        handler.ConnectCallback = async (context, ct) =>
        {
            var socket = new Socket(pinned.AddressFamily, SocketType.Stream, ProtocolType.Tcp) { NoDelay = true };
            try
            {
                await socket.ConnectAsync(new IPEndPoint(pinned, context.DnsEndPoint.Port), ct).ConfigureAwait(false);
                return new NetworkStream(socket, ownsSocket: true);
            }
            catch
            {
                socket.Dispose();
                throw;
            }
        };
        return handler;
    }

    /// <summary>Upload one M4A file. Scribe is asked for the transcript only: no summary, no notification.</summary>
    /// <param name="progress">The part of the file handed to the network, 0 to 1.</param>
    public async Task<ScribeJob> UploadAsync(string audioPath, IProgress<double>? progress, CancellationToken ct)
    {
        long length;
        try { length = new FileInfo(audioPath).Length; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            throw new ScribeException(AudioMessage);
        }
        if (length == 0)
            throw new ScribeException(AudioMessage);
        if (length > MaxAudioBytes)
            throw new ScribeException(TooLargeMessage);

        await ConfirmTrustAsync(ct).ConfigureAwait(false);
        var content = new ScribeUploadContent(audioPath, length, progress);
        using var request = Request(HttpMethod.Post, "/jobs/upload");
        request.Content = content;
        byte[] reply;
        try
        {
            reply = await SendAsync(request, UploadTimeout, ct).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (content.Sent)
        {
            throw new ScribeException(CanceledAfterSendMessage);
        }
        catch (ScribeException ex) when (ex.Message == UnreachableMessage && content.Sent)
        {
            throw new ScribeException(UncertainMessage);
        }
        return ParseJob(reply, null);
    }

    /// <summary>The current state of a job.</summary>
    public async Task<ScribeJob> JobAsync(long id, CancellationToken ct)
    {
        await ConfirmTrustAsync(ct).ConfigureAwait(false);
        using var request = Request(HttpMethod.Get, FormattableString.Invariant($"/jobs/{id}"));
        return ParseJob(await SendAsync(request, RequestTimeout, ct).ConfigureAwait(false), id);
    }

    public void Dispose() => _http.Dispose();

    private HttpRequestMessage Request(HttpMethod method, string path)
    {
        var request = new HttpRequestMessage(method, Origin + path);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));
        request.Headers.Authorization = _auth;
        return request;
    }

    /// <summary>Without a token the server must say that it trusts this network, before every request.</summary>
    private async Task ConfirmTrustAsync(CancellationToken ct)
    {
        if (_auth is not null)
            return;
        using var request = Request(HttpMethod.Get, "/api/auth/me");
        (HttpStatusCode status, byte[]? reply) =
            await ExchangeAsync(request, ConnectTimeout, MaxIdentityBytes, ct).ConfigureAwait(false);
        if (status != HttpStatusCode.OK || reply is null || !IsTrustedIdentity(reply))
            throw new ScribeException(UntrustedMessage);
    }

    private static bool IsTrustedIdentity(byte[] reply)
    {
        try
        {
            using JsonDocument document = JsonDocument.Parse(reply);
            JsonElement root = document.RootElement;
            return root.ValueKind == JsonValueKind.Object
                && root.TryGetProperty("authenticated", out JsonElement authenticated)
                && authenticated.ValueKind == JsonValueKind.True
                && root.TryGetProperty("kind", out JsonElement kind)
                && kind.ValueKind == JsonValueKind.String
                && kind.GetString() == "trusted-lan";
        }
        catch (JsonException)
        {
            return false;
        }
    }

    private async Task<byte[]> SendAsync(HttpRequestMessage request, TimeSpan timeout, CancellationToken ct)
    {
        (HttpStatusCode status, byte[]? reply) =
            await ExchangeAsync(request, timeout, MaxReplyBytes, ct).ConfigureAwait(false);
        if (StatusMessage((int)status) is { } message)
            throw new ScribeException(message);
        return reply ?? throw new ScribeException(BadReplyMessage);
    }

    /// <summary>One request. The body is null when it exceeds <paramref name="maxBytes"/>.</summary>
    private async Task<(HttpStatusCode Status, byte[]? Reply)> ExchangeAsync(
        HttpRequestMessage request, TimeSpan timeout, int maxBytes, CancellationToken ct)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(timeout);
        try
        {
            using HttpResponseMessage response = await _http
                .SendAsync(request, HttpCompletionOption.ResponseHeadersRead, deadline.Token).ConfigureAwait(false);
            using Stream body = await response.Content.ReadAsStreamAsync(deadline.Token).ConfigureAwait(false);
            using var kept = new MemoryStream();
            byte[] buffer = new byte[16 * 1024];
            int read;
            while ((read = await body.ReadAsync(buffer, deadline.Token).ConfigureAwait(false)) > 0)
            {
                if (kept.Length + read > maxBytes)
                    return (response.StatusCode, null);
                kept.Write(buffer, 0, read);
            }
            return (response.StatusCode, kept.ToArray());
        }
        catch (Exception ex) when (ex is HttpRequestException or IOException or OperationCanceledException)
        {
            ct.ThrowIfCancellationRequested(); // the user's cancel; anything else is the network or the deadline
            throw new ScribeException(ex.InnerException is ScribeException inner ? inner.Message : UnreachableMessage);
        }
    }

    /// <summary>What an HTTP status means for the user, or null when the reply can be read.</summary>
    internal static string? StatusMessage(int status) => status switch
    {
        200 or 201 => null,
        >= 300 and <= 399 => "Use the final Scribe server address. Redirects are disabled.",
        401 or 403 => "Scribe denied access. Check the access token.",
        404 => "This server has no such Scribe page. Check the server address.",
        413 => "The audio exceeded the Scribe upload limit.",
        422 => "Scribe could not process this audio.",
        429 => "Scribe request limit reached. Try again later.",
        503 => "Scribe is unavailable or its audio storage is disabled.",
        >= 500 and <= 599 => "Scribe had a server error. Try again later.",
        _ => BadReplyMessage,
    };

    internal static ScribeJob ParseJob(byte[] reply, long? expected)
    {
        try
        {
            using JsonDocument document = JsonDocument.Parse(reply);
            JsonElement root = document.RootElement;
            long id = root.GetProperty("job_id").GetInt64();
            string status = root.GetProperty("status").GetString() ?? "";
            if (id <= 0 || (expected is { } wanted && wanted != id) || !Statuses.Contains(status))
                throw new ScribeException(BadReplyMessage);

            // While the upload is still queued the server may name an older transcript of the same audio.
            long? transcript = null;
            if (status is "archiving" or "done"
                && root.TryGetProperty("transcript", out JsonElement brief) && brief.ValueKind == JsonValueKind.Object)
            {
                long value = brief.GetProperty("id").GetInt64();
                transcript = value > 0 ? value : null;
            }
            return new ScribeJob(id, status, transcript);
        }
        catch (Exception ex) when (ex is JsonException or InvalidOperationException or FormatException
                                       or System.Collections.Generic.KeyNotFoundException)
        {
            throw new ScribeException(BadReplyMessage);
        }
    }

    /// <summary>The multipart body, streamed from disk. The file name on the wire is always <c>audio.m4a</c>:
    /// the name of a local file never leaves the machine.</summary>
    private sealed class ScribeUploadContent : HttpContent
    {
        private readonly string _path;
        private readonly long _length;
        private readonly IProgress<double>? _progress;
        private readonly byte[] _head;
        private readonly byte[] _tail;

        public ScribeUploadContent(string path, long length, IProgress<double>? progress)
        {
            (_path, _length, _progress) = (path, length, progress);
            string boundary = $"okp-{Guid.NewGuid():N}";
            var head = new StringBuilder();
            foreach (string field in new[] { "summarize", "notify" })
                head.Append($"--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\nfalse\r\n");
            head.Append($"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.m4a\"\r\n")
                .Append("Content-Type: audio/mp4\r\n\r\n");
            _head = Encoding.ASCII.GetBytes(head.ToString());
            _tail = Encoding.ASCII.GetBytes($"\r\n--{boundary}--\r\n");
            Headers.TryAddWithoutValidation("Content-Type", $"multipart/form-data; boundary={boundary}");
        }

        /// <summary>The whole body was handed over, so the server may have accepted it.</summary>
        public bool Sent { get; private set; }

        protected override bool TryComputeLength(out long length)
        {
            length = _head.Length + _length + _tail.Length;
            return true;
        }

        protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context)
            => SerializeToStreamAsync(stream, context, CancellationToken.None);

        protected override async Task SerializeToStreamAsync(
            Stream stream, TransportContext? context, CancellationToken ct)
        {
            await stream.WriteAsync(_head, ct).ConfigureAwait(false);
            byte[] buffer = new byte[64 * 1024];
            long left = _length;
            using (FileStream file = OpenAudio())
            {
                while (left > 0)
                {
                    int read = await file.ReadAsync(buffer.AsMemory(0, (int)Math.Min(buffer.Length, left)), ct)
                        .ConfigureAwait(false);
                    if (read == 0)
                        throw new HttpRequestException(AudioMessage, new ScribeException(AudioMessage));
                    await stream.WriteAsync(buffer.AsMemory(0, read), ct).ConfigureAwait(false);
                    left -= read;
                    _progress?.Report((double)(_length - left) / _length);
                }
            }
            await stream.WriteAsync(_tail, ct).ConfigureAwait(false);
            Sent = true;
        }

        private FileStream OpenAudio()
        {
            try { return new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete, 4096, useAsync: true); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                throw new HttpRequestException(AudioMessage, new ScribeException(AudioMessage));
            }
        }
    }
}
