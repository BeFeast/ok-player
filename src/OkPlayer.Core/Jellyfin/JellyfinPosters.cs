namespace OkPlayer.Core.Jellyfin;

/// <summary>Fetches posters for the rows on screen, the latest asked for first, a few at a time, so that a click
/// never waits behind a long list. Kept in memory only. Call it from the UI thread.</summary>
public sealed class JellyfinPosters : IDisposable
{
    private const int MaxKept = 400;

    private readonly JellyfinService _service;
    private readonly List<string> _wanted = [];
    private readonly HashSet<string> _asked = [];
    private readonly Dictionary<string, byte[]> _kept = [];
    private readonly Queue<string> _age = new();
    private int _account;
    private bool _running;

    public JellyfinPosters(JellyfinService service)
    {
        _service = service;
        _service.Changed += Clear;
    }

    /// <summary>A poster arrived: the id and a JPEG.</summary>
    public event Action<string, byte[]>? Loaded;

    internal Task Background { get; private set; } = Task.CompletedTask;

    /// <summary>The poster if it is here. Otherwise it is fetched and <see cref="Loaded"/> follows, once.</summary>
    public byte[]? Get(string id)
    {
        if (_service.DeferringPolicy)
            return null; // a background poster must not withdraw the active reader
        if (_kept.TryGetValue(id, out var image))
            return image;
        if (_asked.Add(id))
            _wanted.Add(id);
        if (!_running && _wanted.Count > 0)
            Background = RunAsync();
        return null;
    }

    /// <summary>Those that did not come may be asked for again.</summary>
    public void Retry()
    {
        if (!_running)
            _asked.IntersectWith(_kept.Keys);
    }

    public void Dispose()
    {
        _service.Changed -= Clear;
        Clear();
    }

    private void Clear()
    {
        _account++;
        _wanted.Clear();
        _asked.Clear();
        _kept.Clear();
        _age.Clear();
    }

    private async Task RunAsync()
    {
        _running = true;
        try
        {
            await Task.Yield(); // let the view name all its rows first
            while (_wanted.Count > 0)
            {
                int count = Math.Min(_wanted.Count, JellyfinRequests.ArtworkBatch);
                string[] batch = [.. _wanted.TakeLast(count)];
                _wanted.RemoveRange(_wanted.Count - count, count);
                int account = _account;
                try
                {
                    foreach (var (id, image) in await _service.ArtworksAsync(batch))
                    {
                        if (account != _account)
                            break;
                        Keep(id, image);
                        Loaded?.Invoke(id, image);
                    }
                }
                catch (Exception e) when (e is JellyfinException or OperationCanceledException)
                {
                    // A row without a poster is still a row.
                }
            }
        }
        finally
        {
            _running = false;
        }
    }

    private void Keep(string id, byte[] image)
    {
        if (_kept.TryAdd(id, image))
            _age.Enqueue(id);
        while (_age.Count > MaxKept)
        {
            string old = _age.Dequeue();
            _kept.Remove(old);
            _asked.Remove(old); // may be fetched again
        }
    }
}
