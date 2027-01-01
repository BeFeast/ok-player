using System.Text.Json;
using System.Text.Json.Nodes;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests.Jellyfin;

/// <summary>Answers <c>okp_queue_resume_request</c> like the shared core for one queue that an earlier start left. The
/// rules themselves are tested there; this holds the shell to its part of the contract.</summary>
internal sealed class FakeQueueCore
{
    private readonly Dictionary<string, (string Profile, Guid Item)> _rows = [];
    private (string Row, double Position)? _place;
    private List<string> _asked = [];
    private JsonNode? _saved;
    private double _savedAt;
    private bool _private, _kept, _aside, _held, _opening;

    /// <summary>The queue that waits is still on disk, as the last start left it.</summary>
    public bool OnDisk { get; private set; }

    /// <summary>A new queue has replaced one that nobody has seen.</summary>
    public bool Replaced { get; private set; }

    /// <summary>What the last quit left for the next start: the entries and the place.</summary>
    public (string[] Items, string Current, double Position)? Kept { get; private set; }

    public QueueResume Resume => _resume ??= new QueueResume("/profile", _ => { }, Answer);
    private QueueResume? _resume;

    /// <summary>An entry that waits for the account with this profile.</summary>
    public string Row(string profile, int item)
    {
        string row = $"okpjellyfin://row{item}/Unavailable";
        _rows[row] = (profile, new Guid(item, 0, 0, new byte[8]));
        return row;
    }

    public ResumedQueue Take(string[] items, int index, double position)
    {
        Read(items, index, position);
        return Resume.Take()!;
    }

    /// <summary>The player has started, and this queue has been read but not shown yet.</summary>
    public void Read(string[] items, int index, double position)
    {
        (_saved, _savedAt) = (new JsonObject
        {
            ["items"] = new JsonArray([.. items.Select(item => (JsonNode)item)]), ["index"] = index, ["repeat"] = "off",
            ["autoAdvance"] = true, ["order"] = new JsonArray(),
        }, position);
        Resume.Launch(named: false, privateSession: false, resume: true);
        Resume.PlayerReady();
    }

    private string Answer(string text)
    {
        var request = JsonDocument.Parse(text).RootElement;
        var reply = new JsonObject { ["queue"] = null, ["position"] = 0, ["waits"] = false };
        switch (request.GetProperty("op").GetString())
        {
            case "take" when _saved is { } saved:
                string current = saved["items"]![saved["index"]!.GetValue<int>()]!.GetValue<string>();
                bool page = current.StartsWith("https://www.youtube.com/", StringComparison.Ordinal);
                bool waits = page || _rows.ContainsKey(current);
                reply["waitsForPlay"] = page;
                if (waits)
                    (_place, _kept, OnDisk) = ((current, _savedAt), true, true);
                (reply["queue"], reply["position"], reply["waits"]) = (saved, _savedAt, waits);
                _saved = null;
                break;
            case "pageOpens":
                _opening = request.GetProperty("opens").GetBoolean();
                break;
            case "pagePlays":
                DropKept();
                break;
            case "leaves" when _opening:
                _saved = null;
                break;
            case "leaves":
                (_saved, _place) = (null, null);
                if (!_private)
                    DropKept();
                break;
            case "replaces":
                Replaced = true;
                break;
            case "leaveUnread":
                _saved = null;
                break;
            case "setAside":
                (_place, _aside, _kept) = (null, _aside || _kept, false);
                break;
            case "discardKept":
                EndAside();
                DropKept();
                break;
            case "hold":
                (_held, _kept, _aside) = (_held || _kept || _aside, false, false);
                break;
            case "giveBack":
                if (request.GetProperty("parked").GetBoolean())
                    (_aside, _held) = (_aside || _held, false);
                else
                    (_kept, _held, _place) = (_kept || _held, false,
                        (request.GetProperty("row").GetString()!, request.GetProperty("position").GetDouble()));
                break;
            case "letGo" or "discardHeld" or "discardHeldWaiting":
                (OnDisk, _held) = (OnDisk && !_held, false);
                break;
            case "setPrivate":
                _private = request.GetProperty("private").GetBoolean();
                break;
            case "restoring":
                EndAside();
                _place = (request.GetProperty("row").GetString()!, request.GetProperty("position").GetDouble());
                break;
            case "rows":
                reply["sources"] = Sources(request);
                break;
            case "answered":
                Change(request, reply);
                break;
            case "quit" when !request.GetProperty("private").GetBoolean():
                Kept = Left(request);
                break;
        }
        reply["reading"] = _saved is not null;
        return reply.ToJsonString();
    }

    private void EndAside() => (_kept, _aside) = (_kept || _aside, false);

    private void DropKept() => (OnDisk, _kept) = (OnDisk && !_kept, false);

    private JsonArray Sources(JsonElement request)
    {
        string? profile = request.GetProperty("profile").GetString(), only = request.GetProperty("only").GetString();
        var profiles = request.GetProperty("earlier").EnumerateArray().Select(earlier => earlier.GetString()).Append(profile).ToList();
        _asked = [.. Items(request).Where(item => _rows.TryGetValue(item, out var row) && profile is not null && !_private
            && profiles.Contains(row.Profile) && (only is null || only == item))];
        return new JsonArray([.. _asked.Select(row => (JsonNode)new JsonObject // sorted, as the core does it
        {
            ["edition"] = "e1", ["item"] = _rows[row].Item, ["kind"] = "jellyfin", ["profile"] = profile,
        })]);
    }

    private void Change(JsonElement request, JsonObject reply)
    {
        string[] streams = [.. request.GetProperty("streams").EnumerateArray().Select(stream => stream.GetString()!)];
        string[] items = Items(request);
        if (streams.Length != _asked.Count || !_asked.Any(items.Contains))
            return;
        reply["rows"] = new JsonArray([.. _asked.Select((row, i) => (JsonNode)new JsonObject { ["row"] = row, ["stream"] = streams[i] })]);
        for (int i = 0; i < streams.Length; i++)
        {
            if (_place is not { } place || place.Row != _asked[i])
                continue;
            if (!_private && !streams[i].EndsWith("/Unavailable", StringComparison.Ordinal) && Current(request) == place.Row)
                reply["start"] = place.Position;
            _place = (streams[i], place.Position);
        }
        _asked = [];
    }

    private (string[], string, double)? Left(JsonElement request)
    {
        if (request.GetProperty("queue").ValueKind == JsonValueKind.Null || !request.GetProperty("resume").GetBoolean())
            return null;
        string current = Current(request);
        double? place = _place is { } known && known.Row == current ? known.Position : null;
        if (request.GetProperty("playing").GetBoolean() && request.GetProperty("position").ValueKind == JsonValueKind.Number)
            place = request.GetProperty("position").GetDouble();
        return place is { } position ? (Items(request), current, position) : null;
    }

    private static string[] Items(JsonElement request) =>
        [.. request.GetProperty("queue").GetProperty("items").EnumerateArray().Select(item => item.GetString()!)];

    private static string Current(JsonElement request) =>
        Items(request)[request.GetProperty("queue").GetProperty("index").GetInt32()];
}
