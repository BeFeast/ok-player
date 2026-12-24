using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Text;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>A Scribe server in memory: records what reached it and answers from a script.</summary>
internal sealed class FakeScribe : HttpMessageHandler
{
    internal sealed record Received(string Method, string Url, string? Authorization, string? ContentType,
        long? ContentLength, byte[] Body)
    {
        public string Text => Encoding.UTF8.GetString(Body);
    }

    private readonly Func<Received, CancellationToken, Task<HttpResponseMessage>> _reply;
    public List<Received> Requests { get; } = [];

    public FakeScribe(Func<Received, CancellationToken, Task<HttpResponseMessage>> reply) => _reply = reply;
    public FakeScribe(Func<Received, HttpResponseMessage> reply) : this((r, _) => Task.FromResult(reply(r))) { }

    public static HttpResponseMessage Json(string body, int status = 200)
        => new((HttpStatusCode)status) { Content = new StringContent(body, Encoding.UTF8, "application/json") };

    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
    {
        byte[] body = request.Content is null ? [] : await request.Content.ReadAsByteArrayAsync(ct);
        var received = new Received(request.Method.Method, request.RequestUri!.AbsoluteUri,
            request.Headers.Authorization?.ToString(), request.Content?.Headers.ContentType?.ToString(),
            request.Content?.Headers.ContentLength, body);
        Requests.Add(received);
        return await _reply(received, ct);
    }
}

public sealed class ScribeClientTests : IDisposable
{
    private const string Server = "https://scribe.example.invalid";
    private const string Trusted = """{"authenticated":true,"kind":"trusted-lan","role":"lan","owner_id":null}""";
    private static readonly IPAddress Lan = IPAddress.Parse("192.168.3.4");
    private readonly string _audio = Path.Combine(Path.GetTempPath(), $"okplayer-Secret Title-{Guid.NewGuid():N}.m4a");

    public ScribeClientTests() => File.WriteAllBytes(_audio, "fixture-aac-audio"u8.ToArray());

    public void Dispose() => File.Delete(_audio);

    private static ScribeClient Client(HttpMessageHandler server, string token = "fixture-token")
        => new(Server, token, null, server);

    private static async Task<string> Refusal(Func<Task> action)
        => (await Assert.ThrowsAsync<ScribeException>(action)).Message;

    [Fact]
    public async Task Upload_SendsTheAudioAsMultipartWithTheToken()
    {
        var server = new FakeScribe(_ => FakeScribe.Json("""{"job_id":5,"status":"queued"}""", 201));
        using ScribeClient client = Client(server);
        ScribeJob job = await client.UploadAsync(_audio, null, default);

        Assert.Equal(new ScribeJob(5, "queued", null), job);
        FakeScribe.Received request = Assert.Single(server.Requests);
        Assert.Equal("POST", request.Method);
        Assert.Equal(Server + "/jobs/upload", request.Url);
        Assert.Equal("Bearer fixture-token", request.Authorization);
        Assert.StartsWith("multipart/form-data; boundary=okp-", request.ContentType);
        string boundary = request.ContentType!.Split("boundary=")[1];
        Assert.Equal(
            $"--{boundary}\r\nContent-Disposition: form-data; name=\"summarize\"\r\n\r\nfalse\r\n"
            + $"--{boundary}\r\nContent-Disposition: form-data; name=\"notify\"\r\n\r\nfalse\r\n"
            + $"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.m4a\"\r\n"
            + "Content-Type: audio/mp4\r\n\r\nfixture-aac-audio"
            + $"\r\n--{boundary}--\r\n",
            request.Text);
        Assert.Equal(request.Body.Length, request.ContentLength);
        Assert.DoesNotContain("Secret Title", request.Text);
    }

    [Fact]
    public async Task Upload_ReportsHowMuchIsSent()
    {
        File.WriteAllBytes(_audio, new byte[200_000]);
        var seen = new List<double>();
        using ScribeClient client = Client(new FakeScribe(_ => FakeScribe.Json("""{"job_id":5,"status":"queued"}""")));
        await client.UploadAsync(_audio, new Reports(seen), default);
        Assert.True(seen.Count > 1);
        Assert.Equal(seen.Order(), seen);
        Assert.Equal(1.0, seen[^1]);
    }

    private sealed class Reports(List<double> seen) : IProgress<double>
    {
        public void Report(double value) => seen.Add(value);
    }

    [Fact]
    public async Task Upload_RefusesMissingEmptyAndOversizedAudioBeforeAnyRequest()
    {
        var server = new FakeScribe(_ => FakeScribe.Json("{}"));
        using ScribeClient client = Client(server);
        Assert.Equal(ScribeClient.AudioMessage, await Refusal(() => client.UploadAsync(_audio + ".gone", null, default)));
        File.WriteAllBytes(_audio, []);
        Assert.Equal(ScribeClient.AudioMessage, await Refusal(() => client.UploadAsync(_audio, null, default)));
        using (FileStream file = File.OpenWrite(_audio))
            file.SetLength(ScribeClient.MaxAudioBytes + 1);
        Assert.Equal(ScribeClient.TooLargeMessage, await Refusal(() => client.UploadAsync(_audio, null, default)));
        Assert.Empty(server.Requests);
    }

    [Theory]
    [InlineData("http://scribe.example.invalid")]
    [InlineData("https://user@scribe.example.invalid")]
    [InlineData("https://scribe.example.invalid/path")]
    [InlineData("https://scribe.example.invalid?query")]
    [InlineData("https://scribe.example.invalid#fragment")]
    [InlineData("https://scribe.example.invalid:0")]
    [InlineData("https://")]
    [InlineData("scribe.example.invalid")]
    [InlineData("")]
    public void Server_MustBeABareHttpsOrigin(string server)
        => Assert.Equal(ScribeClient.ServerMessage,
            Assert.Throws<ScribeException>(() => new ScribeClient(server, "fixture", null)).Message);

    [Theory]
    [InlineData("")]
    [InlineData("   ")]
    [InlineData("bad\r\nheader: x")]
    [InlineData("two words")]
    [InlineData("t\u00F6ken")]
    public void Token_MustBeAUsableHeaderValue(string token)
    {
        var refused = Assert.Throws<ScribeException>(() => new ScribeClient(Server, token, null));
        Assert.Equal(ScribeClient.TokenMessage, refused.Message); // and never the token itself
    }

    [Fact]
    public void WithoutAToken_TheServerMustBeOnAPrivateNetwork()
    {
        new ScribeClient(Server, "", Lan).Dispose();
        foreach (string address in new[] { "127.0.0.1", "0.0.0.0", "203.0.113.2", "169.254.1.2" })
            Assert.Throws<ScribeException>(() => new ScribeClient(Server, "", IPAddress.Parse(address)));
        foreach (string server in new[] { "https://localhost", "https://127.0.0.1" })
            Assert.Throws<ScribeException>(() => new ScribeClient(server, "", Lan));
    }

    [Fact]
    public async Task WithoutAToken_TheServerConfirmsTrustBeforeEveryRequest()
    {
        var server = new FakeScribe(r => FakeScribe.Json(
            r.Url.EndsWith("/api/auth/me") ? Trusted : """{"job_id":5,"status":"queued"}"""));
        using var client = new ScribeClient(Server, "", Lan, server);
        await client.UploadAsync(_audio, null, default);
        await client.JobAsync(5, default);
        Assert.Equal(
            [Server + "/api/auth/me", Server + "/jobs/upload", Server + "/api/auth/me", Server + "/jobs/5"],
            server.Requests.Select(r => r.Url));
        Assert.All(server.Requests, r => Assert.Null(r.Authorization));
    }

    [Theory]
    [InlineData(200, "<html>Sign in</html>")]
    [InlineData(200, """{"trusted_network":true}""")]
    [InlineData(200, """{"authenticated":false,"kind":"trusted-lan"}""")]
    [InlineData(200, """{"authenticated":"true","kind":"trusted-lan"}""")]
    [InlineData(200, """{"authenticated":true,"kind":"clerk"}""")]
    [InlineData(200, "[]")]
    [InlineData(201, Trusted)]
    [InlineData(307, Trusted)]
    [InlineData(401, Trusted)]
    public async Task WithoutAToken_AnUntrustedAnswerSendsNoAudio(int status, string body)
    {
        var server = new FakeScribe(_ => FakeScribe.Json(body, status));
        using var client = new ScribeClient(Server, "", Lan, server);
        Assert.Equal(ScribeClient.UntrustedMessage, await Refusal(() => client.UploadAsync(_audio, null, default)));
        Assert.Equal(Server + "/api/auth/me", Assert.Single(server.Requests).Url);
    }

    [Theory]
    [InlineData(302, "Redirects are disabled")]
    [InlineData(401, "denied access")]
    [InlineData(403, "denied access")]
    [InlineData(404, "Check the server address")]
    [InlineData(413, "upload limit")]
    [InlineData(422, "could not process")]
    [InlineData(429, "request limit")]
    [InlineData(500, "server error")]
    [InlineData(502, "server error")]
    [InlineData(503, "unavailable")]
    [InlineData(418, "Unexpected Scribe response")]
    public async Task HttpErrors_AreExplainedWithoutTheReplyOrTheToken(int status, string expected)
    {
        var server = new FakeScribe(_ => FakeScribe.Json("""{"detail":"private reply"}""", status));
        using ScribeClient client = Client(server);
        string message = await Refusal(() => client.UploadAsync(_audio, null, default));
        Assert.Contains(expected, message);
        Assert.DoesNotContain("private reply", message);
        Assert.DoesNotContain("fixture-token", message);
        Assert.Single(server.Requests); // not retried, not redirected
    }

    [Fact]
    public async Task NetworkFailure_SaysWhetherTheAudioMayHaveArrived()
    {
        // The fake reads the whole body before it fails, as a server that dies while answering.
        using ScribeClient late = Client(new FakeScribe(_ => throw new HttpRequestException("fixture-token")));
        Assert.Equal(ScribeClient.UncertainMessage, await Refusal(() => late.UploadAsync(_audio, null, default)));
        Assert.Equal(ScribeClient.UnreachableMessage, await Refusal(() => late.JobAsync(5, default)));

        using ScribeClient early = Client(new Unreachable());
        Assert.Equal(ScribeClient.UnreachableMessage, await Refusal(() => early.UploadAsync(_audio, null, default)));
    }

    private sealed class Unreachable : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
            => throw new HttpRequestException("no route");
    }

    private sealed class CancelBeforeBody(CancellationTokenSource cancel) : HttpMessageHandler
    {
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            cancel.Cancel();
            await Task.Delay(Timeout.Infinite, ct);
            return FakeScribe.Json("{}");
        }
    }

    [Fact]
    public async Task Cancel_BeforeUploadFinishes_RemainsCanceled()
    {
        using var cancel = new CancellationTokenSource();
        using ScribeClient client = Client(new CancelBeforeBody(cancel));
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => client.UploadAsync(_audio, null, cancel.Token));
    }

    [Fact]
    public async Task Cancel_AfterAudioUploaded_ReturnsUncertainOutcome()
    {
        using var cancel = new CancellationTokenSource();
        // FakeScribe reads the entire multipart body before calling the delegate, so content.Sent is true.
        using ScribeClient client = Client(new FakeScribe(async (_, ct) =>
        {
            cancel.Cancel();
            await Task.Delay(Timeout.Infinite, ct);
            return FakeScribe.Json("{}");
        }));
        string message = await Refusal(() => client.UploadAsync(_audio, null, cancel.Token));
        Assert.Equal(ScribeClient.CanceledAfterSendMessage, message);
        Assert.True(ScribeClient.IsUncertainOutcome(message));
        Assert.True(ScribeClient.IsUncertainOutcome(ScribeClient.UncertainMessage));
        Assert.False(ScribeClient.IsUncertainOutcome(ScribeClient.UnreachableMessage));
    }

    [Theory]
    [InlineData("queued", null)]
    [InlineData("downloading", null)]
    [InlineData("transcribing", null)]
    [InlineData("summarizing", null)]
    [InlineData("failed", null)]
    [InlineData("archiving", 8L)]
    [InlineData("done", 8L)]
    public async Task Job_NamesATranscriptOnlyOnceThisUploadIsTranscribed(string status, long? transcript)
    {
        using ScribeClient client = Client(new FakeScribe(_ =>
            FakeScribe.Json($$"""{"job_id":4,"status":"{{status}}","transcript":{"id":8},"url":"ignored"}""")));
        Assert.Equal(new ScribeJob(4, status, transcript), await client.JobAsync(4, default));
    }

    [Theory]
    [InlineData("""{"job_id":5,"status":"done"}""")] // another job
    [InlineData("""{"job_id":0,"status":"done"}""")]
    [InlineData("""{"job_id":4,"status":"surprise"}""")]
    [InlineData("""{"job_id":"4","status":"done"}""")]
    [InlineData("""{"job_id":4}""")]
    [InlineData("""{"job_id":4,"status":"done","transcript":{}}""")]
    [InlineData("[]")]
    [InlineData("<html>Sign in</html>")]
    public async Task Job_RefusesAnUnexpectedReply(string body)
    {
        using ScribeClient client = Client(new FakeScribe(_ => FakeScribe.Json(body)));
        Assert.Equal(ScribeClient.BadReplyMessage, await Refusal(() => client.JobAsync(4, default)));
    }

    [Fact]
    public async Task Job_RefusesAnEndlessReply()
    {
        // A good answer with 9 MB of spaces behind it: only its size is wrong.
        using ScribeClient client = Client(new FakeScribe(_ => FakeScribe.Json(
            """{"job_id":4,"status":"queued"}""" + new string(' ', 9 * 1024 * 1024))));
        Assert.Equal(ScribeClient.BadReplyMessage, await Refusal(() => client.JobAsync(4, default)));
    }

    [Fact]
    public void TranscriptUrl_IsThePageOnTheConfiguredServer()
    {
        using var client = new ScribeClient(Server + "/", "fixture", null);
        Assert.Equal(Server + "/#/transcript/19", client.TranscriptUrl(19));
    }

    [Fact]
    public void Handler_FollowsNoRedirectsKeepsNoCookiesAndPinsPastTheProxy()
    {
        using SocketsHttpHandler token = ScribeClient.CreateHandler(null);
        using SocketsHttpHandler pinned = ScribeClient.CreateHandler(Lan);
        Assert.All(new[] { token, pinned }, h => Assert.False(h.AllowAutoRedirect || h.UseCookies));
        Assert.True(token.UseProxy);
        Assert.False(pinned.UseProxy);
    }

    [Fact]
    public async Task Handler_ConnectsToThePinnedAddressAndKeepsTheServerName()
    {
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        int port = ((IPEndPoint)listener.LocalEndpoint).Port;
        Task<string> served = Task.Run(async () =>
        {
            using TcpClient peer = await listener.AcceptTcpClientAsync();
            using NetworkStream stream = peer.GetStream();
            var head = new StringBuilder();
            byte[] buffer = new byte[4096];
            while (!head.ToString().Contains("\r\n\r\n"))
            {
                int read = await stream.ReadAsync(buffer);
                if (read == 0) break;
                head.Append(Encoding.ASCII.GetString(buffer, 0, read));
            }
            await stream.WriteAsync("HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"u8.ToArray());
            return head.ToString();
        });
        using var http = new HttpClient(ScribeClient.CreateHandler(IPAddress.Loopback))
        {
            Timeout = TimeSpan.FromSeconds(20),
        };
        // The name does not exist: only the pinned address can answer.
        using HttpResponseMessage reply = await http.GetAsync($"http://scribe.example.invalid:{port}/");
        Assert.Equal(HttpStatusCode.OK, reply.StatusCode);
        Assert.Contains($"Host: scribe.example.invalid:{port}", await served);
    }
}
