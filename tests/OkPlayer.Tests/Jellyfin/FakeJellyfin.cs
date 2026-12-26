using System.Text.Json;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Answers like the shared core, from a table of actions, and keeps what it was asked.</summary>
internal sealed class FakeJellyfin
{
    public const string Password = "pass-SECRET-1";
    public const string Token = "token-SECRET-2";
    public const string Stream = "okpjellyfin://ticket-SECRET-3/Jellyfin.mkv";
    public const string Server = "https://media-SECRET-4.example.org";
    public static readonly string[] Secrets = [Password, Token, Stream, "ticket-SECRET-3", "media-SECRET-4"];

    public const string Movies = "00000000000000000000000000000001";
    public const string Shows = "00000000000000000000000000000002";
    public const string Series = "00000000000000000000000000000003";
    public const string Season = "00000000000000000000000000000004";

    private readonly Dictionary<string, Func<JsonElement, string>> _answers = new()
    {
        ["login"] = _ => """{"user":"Ada"}""",
        ["restore"] = _ => """{"user":"Ada","hint":"aGludA=="}""",
        ["visibility"] = _ => $$"""
            {"libraries":[
              {"id":"{{Movies}}","title":"Movies","kind":"CollectionFolder","folder":true,"collection":"movies"},
              {"id":"{{Shows}}","title":"Shows","kind":"CollectionFolder","folder":true,"collection":"tvshows"}]}
            """,
        ["credential"] = _ => $$"""{"credential":"{{Token}}","server":"{{Server}}"}""",
        ["resume"] = _ => Items(Video("a1", "Half seen", position: 600)),
        ["recent"] = _ => Items(Video("a2", "Fresh")),
        ["search"] = request => Items(Video("s1", "Found " + request.GetProperty("query").GetString())),
        ["children"] = _ => """{"entries":[],"nextOffset":null,"sortable":true}""",
        ["artworks"] = request => JsonSerializer.Serialize(new
        {
            images = request.GetProperty("ids").EnumerateArray().ToDictionary(id => id.GetString()!, _ => "AQID"),
        }),
        ["play"] = _ => $$"""{"stream":"{{Stream}}","canResume":true}""",
        ["queuemusic"] = request => JsonSerializer.Serialize(new
        {
            streams = request.GetProperty("ids").EnumerateArray().Select(id => SongStream(id.GetString()!)),
        }),
        ["logout"] = _ => "{}",
        ["observe"] = _ => """{"saved":true}""",
        ["consent"] = request => $$"""{"sync":{{(request.GetProperty("enabled").GetBoolean() ? "true" : "false")}}}""",
        ["history"] = _ => Home([Video("a1", "Half seen", position: 900)], [Video("a2", "Fresh")]),
        ["clearviewing"] = _ => """{"home":{"continuing":[],"recent":[]}}""",
        ["retainviewing"] = _ => """{"home":{"continuing":[],"recent":[]}}""",
    };

    private readonly Lock _gate = new();
    private readonly List<JsonElement> _requests = [];

    public int Opened { get; private set; }
    public int Closed { get; private set; }

    /// <summary>How many requests had come when reports were cancelled, for each time.</summary>
    public List<int> Cancelled { get; } = [];
    public OkpCoreException? CoreFailure { get; set; }

    /// <summary>What the service told of films, as the core reads it.</summary>
    public List<string> FilmEvents { get; } = [];

    /// <summary>What the core answers to them.</summary>
    public Func<JsonElement, bool> OnFilmEvent { get; set; } = _ => true;

    public bool FilmEvent(string text)
    {
        FilmEvents.Add(text);
        return OnFilmEvent(JsonDocument.Parse(text).RootElement);
    }

    /// <summary>What the core does with a request before those that wait for the server. Null: all of it waits.</summary>
    public Func<JsonElement, string?> OnAhead { get; set; } = _ => null;

    /// <summary>What passed there, in this order.</summary>
    public IReadOnlyList<string> Passed
    {
        get
        {
            lock (_gate)
                return [.. _passed];
        }
    }

    private readonly List<string> _passed = [];

    public Func<JsonElement, string> this[string action]
    {
        get => _answers[action];
        set => _answers[action] = value;
    }

    public const string Refusal = """{"accessDenied":true,"error":"This Jellyfin account cannot access that resource."}""";

    /// <summary>The songs that open no more.</summary>
    public HashSet<string> WithdrawnSongs { get; } = [];

    public IJellyfinTransport Connect()
    {
        if (CoreFailure is { } failure)
            throw failure;
        Opened++;
        return new Transport(this);
    }

    public IReadOnlyList<JsonElement> Requests(string? action = null)
    {
        lock (_gate)
            return [.. _requests.Where(request => action is null || Action(request) == action)];
    }

    public IReadOnlyList<string> Actions => [.. Requests().Select(Action)];

    public static string Video(string id, string title, double position = 0, string more = "") =>
        $$"""{"id":"{{id}}","title":"{{title}}","kind":"Movie","year":1999,"series":null,"overview":null,"duration":7200.0,"position":{{position}},"progress":0.25,"artwork":true,"genres":[],"multiple":false,"played":false,"favorite":false{{more}}}""";

    public static string Items(params string[] videos) => $$"""{"items":[{{string.Join(',', videos)}}]}""";

    public static string Home(string[] continuing, string[] recent) =>
        $$$"""{"items":[],"home":{"continuing":[{{{string.Join(',', continuing)}}}],"recent":[{{{string.Join(',', recent)}}}]}}""";

    public static string Folder(string id, string title, string kind) =>
        $$"""{"id":"{{id}}","title":"{{title}}","kind":"{{kind}}","folder":true,"collection":null,"artwork":true}""";

    public static string Entry(string id, string title) =>
        $$"""{"id":"{{id}}","title":"{{title}}","kind":"Movie","folder":false,"collection":null,"video":{{Video(id, title)}}}""";

    /// <summary>The core names a song the same way for as long as the policy holds.</summary>
    public static string SongStream(string id) => $"okpjellyfin://ticket-SECRET-3-{id}/Music.audio";

    public static string Album(string id, string title, string artist, int year) =>
        $$"""{"id":"{{id}}","title":"{{title}}","kind":"MusicAlbum","folder":true,"collection":null,"artists":["{{artist}}"],"year":{{year}},"disc":null,"number":null,"duration":2400.0,"artwork":true}""";

    public static string Song(string id, string title, string kind = "Audio") =>
        $$"""{"id":"{{id}}","title":"{{title}}","kind":"{{kind}}","folder":false,"collection":null,"artists":["Ada","Bo"],"year":null,"disc":1,"number":2,"duration":225.4}""";

    public static string Children(long? next, params string[] entries) =>
        $$"""{"entries":[{{string.Join(',', entries)}}],"nextOffset":{{next?.ToString() ?? "null"}},"sortable":true}""";

    public static string Error(string message, bool expired = false, string more = "") =>
        $$"""{"error":"{{message}}","expired":{{(expired ? "true" : "false")}}{{more}}}""";

    private static string Action(JsonElement request) => request.GetProperty("action").GetString()!;

    private sealed class Transport(FakeJellyfin owner) : IJellyfinTransport
    {
        private bool _disposed;

        public JellyfinReply Request(string request)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            var json = JsonDocument.Parse(request).RootElement;
            lock (owner._gate)
                owner._requests.Add(json);
            return Reply(owner._answers[Action(json)](json));
        }

        public JellyfinReply? Ahead(string request)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            var json = JsonDocument.Parse(request).RootElement;
            lock (owner._gate)
                owner._passed.Add(Action(json));
            return owner.OnAhead(json) is { } answer ? Reply(answer) : null;
        }

        private static JellyfinReply Reply(string answer)
        {
            var body = JsonDocument.Parse(answer).RootElement;
            var failure = body.Deserialize(JellyfinJson.Default.JellyfinFailure)!;
            return new JellyfinReply(body, failure.Error, failure.Expired, failure.ServerChanged);
        }

        public void CancelReports()
        {
            lock (owner._gate)
                owner.Cancelled.Add(owner._requests.Count);
        }

        public void Dispose()
        {
            _disposed = true;
            lock (owner._gate)
                owner.Closed++;
        }
    }
}

internal sealed class MemoryStore : IJellyfinSessionStore
{
    public JellyfinSavedSession? Saved { get; set; }
    public bool Works { get; set; } = true;
    public int Loads { get; private set; }

    public JellyfinSavedSession? Load()
    {
        Loads++;
        return Saved;
    }

    public bool Save(JellyfinSavedSession session)
    {
        if (Works)
            Saved = session;
        return Works;
    }

    public bool Forget()
    {
        if (Works)
            Saved = null;
        return Works;
    }
}

/// <summary>A service over <see cref="FakeJellyfin"/>, with everything a test may switch.</summary>
internal sealed class JellyfinFixture : IDisposable
{
    /// <param name="history">Where the viewing history goes, or null for none.</param>
    public JellyfinFixture(JellyfinHistoryPlace? history = null) => Service = new JellyfinService(
        Core.Connect, Store, () => Private, line =>
        {
            lock (Log)
                Log.Add(line);
        }, history, Core.FilmEvent, Core.WithdrawnSongs.Contains)
    {
        FromPrivate = stream => FromPrivate(stream),
    };

    public FakeJellyfin Core { get; } = new();
    public MemoryStore Store { get; } = new();
    public List<string> Log { get; } = [];
    public bool Private { get; set; }
    public Func<string, bool> FromPrivate { get; set; } = _ => false;
    public JellyfinService Service { get; }

    public Task SignInAsync(bool remember = true) =>
        Service.SignInAsync(FakeJellyfin.Server, "Ada", FakeJellyfin.Password, remember);

    /// <summary>Everything that was sent before this has reached the core: requests keep their order.</summary>
    public Task SettleAsync() => Service.RecentAsync();

    public void Dispose() => Service.Dispose();
}
