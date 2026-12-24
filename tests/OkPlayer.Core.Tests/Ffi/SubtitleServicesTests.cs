using System.Text.Json;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Subtitle windows, without any service on the network.</summary>
[Collection(RealEngine.Name)]
public sealed class SubtitleServicesTests : IDisposable
{
    private readonly MediaScratch _media = new();

    public void Dispose() => _media.Dispose();

    private static SubtitleServicesReply Ask(SubtitleServices services, object request) =>
        services.Request(JsonSerializer.Serialize(request));

    [LiveMpvFact]
    public void Local_subtitles_are_previewed_then_saved_next_to_the_film()
    {
        var film = _media.Write("Film.mkv", "");
        var subtitles = _media.Write("other.srt", "1\n00:00:01,000 --> 00:00:02,500\nПривет 🎬\n");
        using var services = new SubtitleServices();
        var local = new { action = "local", path = subtitles, media = film, @private = false };

        var preview = Ask(services, local);
        Assert.Null(preview.Error);
        Assert.Equal(1, preview.Body.GetProperty("count").GetInt32());
        Assert.Equal("Привет 🎬", preview.Body.GetProperty("rows")[0].GetProperty("text").GetString());
        Assert.DoesNotContain("Привет", preview.ToString());

        var saved = Ask(services, new { action = "save", media = film, @private = false });
        Assert.Null(saved.Error);
        Assert.Contains("Привет 🎬", File.ReadAllText(saved.Body.GetProperty("path").GetString()!));
        Assert.NotNull(Ask(services, new { action = "save", media = film, @private = false }).Error);

        // A window on a stream does not take a local film.
        using var stream = SubtitleServices.ForStream("okpjellyfin://a/movie.mkv");
        Assert.NotNull(Ask(stream, local).Error);
    }

    [LiveMpvFact]
    public void A_bad_request_gets_a_message()
    {
        using var services = new SubtitleServices();

        foreach (var request in new[] { "", "{", "{}", """{"action":"unknown","private":false}""" })
            Assert.Equal("Check the subtitle request and try again.", services.Request(request).Error);
        Assert.Throws<ArgumentNullException>("request", () => services.Request(null!));
        Assert.Throws<ArgumentException>("request", () => services.Request("{\0}"));
        Assert.Throws<ArgumentException>("request", () => services.Request("\ud800"));
        Assert.Throws<ArgumentException>("location", () => SubtitleServices.ForStream("\ud800"));
    }

    [LiveMpvFact]
    public void A_cancelled_transcription_fetches_nothing()
    {
        using var session = new Session(SessionTests.Config(_media, new SessionOption("vo", "null")));
        using var services = SubtitleServices.ForYouTube(session, "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "Песня");
        Assert.NotNull(services);

        // Preparing is offline.
        var plan = Ask(services, new
        {
            action = "prepare", server = "https://scribe.example.invalid", token = "t", start = "0", end = "0",
            duration = 20.0, youtube = true, @private = false,
        });
        Assert.Null(plan.Error);
        Assert.Equal(20, plan.Body.GetProperty("end").GetDouble());
        services.CancelTranscription();
        Assert.Equal("Transcription canceled.",
            Ask(services, new { action = "extract", youtube = true, @private = false }).Error);

        Assert.Null(SubtitleServices.ForYouTube(session, "https://example.com/watch"));
        Assert.Throws<ArgumentException>("title", () => SubtitleServices.ForYouTube(session, "a", "\0"));
        Assert.Throws<ArgumentNullException>("session", () => SubtitleServices.ForYouTube(null!, "a"));
    }

    [LiveMpvFact]
    public unsafe void Disposed_null_and_bad_utf8_are_refused()
    {
        var services = new SubtitleServices();
        services.Dispose();
        services.Dispose();
        Assert.Throws<ObjectDisposedException>(() => services.Request("{}"));
        Assert.Throws<ObjectDisposedException>(services.CancelTranscription);

        using var none = new SubtitleServicesHandle();
        using var noToken = LiveMpvMethods.okp_subtitle_services_cancel_token(none);
        Assert.True(noToken.IsInvalid);
        LiveMpvMethods.okp_transcription_cancel(noToken);
        fixed (byte* bad = new byte[] { 0xFF, 0 }, empty = "{}\0"u8)
        {
            using var forNull = LiveMpvMethods.okp_subtitle_services_for_stream(null);
            using var forBad = LiveMpvMethods.okp_subtitle_services_for_stream(bad);
            using var noSession = new SessionHandle();
            using var forNoSession = LiveMpvMethods.okp_subtitle_services_for_youtube(noSession, empty, null);
            using var live = LiveMpvMethods.okp_subtitle_services_new();
            using var fromNone = LiveMpvMethods.okp_subtitle_services_request(none, empty);
            using var ofNull = LiveMpvMethods.okp_subtitle_services_request(live, null);
            Assert.True(forNull.IsInvalid && forBad.IsInvalid && forNoSession.IsInvalid && fromNone.IsInvalid && ofNull.IsInvalid);
        }
    }
}
