using OkPlayer.Core;

namespace OkPlayer.Tests;

public sealed class ScribeSendTests : IDisposable
{
    private const string Server = "https://scribe.example.invalid";
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"okplayer-scribe-send-{Guid.NewGuid():N}");
    private readonly List<ScribeProgress> _progress = [];
    private bool _private;

    public void Dispose()
    {
        if (Directory.Exists(_directory))
            Directory.Delete(_directory, recursive: true);
    }

    private sealed class Sink(List<ScribeProgress> seen) : IProgress<ScribeProgress>
    {
        public void Report(ScribeProgress value) => seen.Add(value);
    }

    private static Task Extract(string path, CancellationToken ct) => File.WriteAllTextAsync(path, "aac", ct);

    private async Task<ScribeJob> Run(FakeScribe server, Func<string, CancellationToken, Task>? extract = null,
        double duration = 90, CancellationToken ct = default)
    {
        using var client = new ScribeClient(Server, "fixture", null, server);
        var send = new ScribeSend(client, extract ?? Extract, () => _private, TimeSpan.FromMilliseconds(1));
        return await send.RunAsync(duration, _directory, new Sink(_progress), ct);
    }

    private static FakeScribe Replies(params string[] replies)
    {
        var queue = new Queue<string>(replies);
        return new FakeScribe(_ => queue.Dequeue() is var next && next.StartsWith('{')
            ? FakeScribe.Json(next)
            : FakeScribe.Json("{}", int.Parse(next)));
    }

    private void AssertNoAudioLeft() => Assert.Empty(Directory.GetFiles(_directory));

    [Fact]
    public async Task Run_ExtractsUploadsAndWaitsForTheTranscript()
    {
        FakeScribe server = Replies(
            """{"job_id":5,"status":"queued"}""",
            """{"job_id":5,"status":"transcribing"}""",
            "502", // a dropped answer does not end the job
            """{"job_id":5,"status":"done","transcript":{"id":19}}""");
        ScribeJob job = await Run(server);

        Assert.Equal(new ScribeJob(5, "done", 19), job);
        Assert.Contains("\r\n\r\naac\r\n--", server.Requests[0].Text);
        Assert.Equal([Server + "/jobs/upload", Server + "/jobs/5", Server + "/jobs/5", Server + "/jobs/5"],
            server.Requests.Select(r => r.Url));
        Assert.Equal(
            [ScribeStage.Extracting, ScribeStage.Uploading, ScribeStage.Accepted, ScribeStage.Transcribing],
            _progress.Select(p => p.Stage).Distinct());
        AssertNoAudioLeft();
    }

    [Fact]
    public async Task Run_ReportsAFailedJob()
    {
        FakeScribe server = Replies("""{"job_id":5,"status":"queued"}""", """{"job_id":5,"status":"failed"}""");
        var failed = await Assert.ThrowsAsync<ScribeException>(() => Run(server));
        Assert.Contains("job 5 failed", failed.Message);
    }

    [Fact]
    public async Task Run_EndsWhenScribeIsDoneWithoutATranscript()
        => Assert.Equal(new ScribeJob(5, "done", null), await Run(Replies("""{"job_id":5,"status":"done"}""")));

    [Fact]
    public async Task Run_DeletesTheAudioWhenTheUploadOrTheExtractionFails()
    {
        await Assert.ThrowsAsync<ScribeException>(() => Run(Replies("413")));
        AssertNoAudioLeft();

        FakeScribe server = Replies();
        await Assert.ThrowsAsync<ScribeException>(() => Run(server, async (path, ct) =>
        {
            await Extract(path, ct);
            throw new ScribeException("no audio");
        }));
        AssertNoAudioLeft();
        Assert.Empty(server.Requests);
    }

    [Fact]
    public async Task Run_SendsNothingInAPrivateSession()
    {
        _private = true;
        bool extracted = false;
        FakeScribe server = Replies();
        var refused = await Assert.ThrowsAsync<ScribeException>(() => Run(server, (path, ct) =>
        {
            extracted = true;
            return Extract(path, ct);
        }));
        Assert.Equal(ScribeSend.PrivateMessage, refused.Message);
        Assert.False(extracted);

        // It starts while the audio is being extracted.
        _private = false;
        await Assert.ThrowsAsync<ScribeException>(() => Run(server, async (path, ct) =>
        {
            await Extract(path, ct);
            _private = true;
        }));
        Assert.Empty(server.Requests);
        AssertNoAudioLeft();
    }

    [Fact]
    public async Task Run_StopsAskingOnceAPrivateSessionStarts()
    {
        var server = new FakeScribe(_ =>
        {
            _private = true;
            return FakeScribe.Json("""{"job_id":5,"status":"queued"}""");
        });
        Assert.Equal(new ScribeJob(5, "queued", null), await Run(server));
        Assert.Single(server.Requests);
    }

    [Fact]
    public async Task Cancel_DuringTheExtractionSendsNothing()
    {
        using var cancel = new CancellationTokenSource();
        FakeScribe server = Replies();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => Run(server, async (path, ct) =>
        {
            await Extract(path, CancellationToken.None);
            cancel.Cancel();
        }, ct: cancel.Token));
        Assert.Empty(server.Requests);
        AssertNoAudioLeft();
    }

    [Fact]
    public async Task Cancel_AfterScribeAcceptedOnlyStopsWaiting()
    {
        using var cancel = new CancellationTokenSource();
        int asked = 0;
        var server = new FakeScribe(_ =>
        {
            if (++asked == 2)
                cancel.Cancel();
            return FakeScribe.Json("""{"job_id":5,"status":"transcribing"}""");
        });
        Assert.Equal(5, (await Run(server, ct: cancel.Token)).Id);
        Assert.Equal(2, asked);
    }

    [Theory]
    [InlineData(0.5)]
    [InlineData(14_401)]
    [InlineData(double.NaN)]
    [InlineData(double.PositiveInfinity)]
    public async Task Run_RefusesALengthScribeDoesNotTake(double seconds)
    {
        FakeScribe server = Replies();
        var refused = await Assert.ThrowsAsync<ScribeException>(() => Run(server, duration: seconds));
        Assert.Equal(ScribeSend.LengthMessage, refused.Message);
        Assert.Empty(server.Requests);
    }

    [Theory]
    [InlineData(@"C:\Films\Movie.mkv", true)]
    [InlineData(@"\\server\share\Movie.mkv", true)]
    [InlineData("https://example.org/film.mp4", false)]
    [InlineData("", false)]
    [InlineData(null, false)]
    public void IsLocalFile_LeavesStreamsOut(string? path, bool expected)
        => Assert.Equal(expected, ScribeSend.IsLocalFile(path));

    [Fact]
    public void AudioStream_IsThePositionOfTheSelectedTrack()
    {
        static ScribeAudioTrack Track(long id, bool selected = false, bool external = false)
            => new(id, selected, external);

        Assert.Equal(1, ScribeSend.AudioStream([Track(1), Track(2, selected: true), Track(3)]));
        Assert.Equal(0, ScribeSend.AudioStream([Track(1), Track(2)])); // audio is off
        Assert.Equal(1, ScribeSend.AudioStream([Track(2, selected: true), Track(1)]));
        Assert.Equal(ScribeSend.NoAudioMessage,
            Assert.Throws<ScribeException>(() => ScribeSend.AudioStream([])).Message);
        Assert.Equal(ScribeSend.ExternalAudioMessage, Assert.Throws<ScribeException>(
            () => ScribeSend.AudioStream([Track(1), Track(2, selected: true, external: true)])).Message);
    }

    [Fact]
    public void FfmpegArguments_TakeOneStreamAndDropWhatNamesTheFile()
    {
        Assert.Equal(
            "-nostdin -loglevel error -y -protocol_whitelist file -i \"C:\\My Films\\A.mkv\" -map 0:a:2 "
            + "-vn -sn -dn -map_metadata -1 -map_chapters -1 -ac 1 -c:a aac -b:a 64k -f ipod \"C:\\T\\o.m4a\"",
            ScribeSend.FfmpegArguments(@"C:\My Films\A.mkv", 2, @"C:\T\o.m4a"));
        Assert.Throws<ScribeException>(() => ScribeSend.FfmpegArguments("a\" -i \"b", 0, "o.m4a"));
    }
}
