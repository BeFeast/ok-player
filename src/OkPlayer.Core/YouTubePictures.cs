namespace OkPlayer.Core;

/// <summary>Pictures of the videos on screen, the latest asked for first. They stay in memory: a private session
/// leaves none on the disk. Call it from the UI thread.</summary>
public sealed class YouTubePictures : IDisposable
{
    internal const int MaxKept = 200;
    internal const int MaxLoading = 4;
    private const int MaxBytes = 2 * 1024 * 1024;

    private static readonly string[] Hosts = ["ytimg.com", "ggpht.com", "googleusercontent.com"];
    private static readonly Lazy<HttpClient> Http = new(() => new HttpClient(
        new SocketsHttpHandler { AllowAutoRedirect = false, UseCookies = false })
    {
        Timeout = TimeSpan.FromSeconds(15),
        MaxResponseContentBufferSize = MaxBytes,
    });

    private readonly Func<Uri, CancellationToken, Task<byte[]>> _download;
    private readonly List<string> _wanted = [];
    private readonly HashSet<string> _asked = [];
    private readonly Dictionary<string, byte[]> _kept = [];
    private readonly Queue<string> _age = new();
    private CancellationTokenSource _open = new();
    private int _running;

    public YouTubePictures() : this(DownloadAsync) { }

    internal YouTubePictures(Func<Uri, CancellationToken, Task<byte[]>> download) => _download = download;

    /// <summary>Fetch one file: without cookies, without following a redirect, and with a limit on its size.</summary>
    internal static Task<byte[]> DownloadAsync(Uri address, CancellationToken cancellation) =>
        Http.Value.GetByteArrayAsync(address, cancellation);

    /// <summary>A picture arrived: its address and the file.</summary>
    public event Action<string, byte[]>? Loaded;

    /// <summary>The picture if it is here. Otherwise it is fetched and <see cref="Loaded"/> follows. One that failed
    /// is fetched again when it is asked for again.</summary>
    public byte[]? Get(string? address)
    {
        if (address is null || Allowed(address) is null)
            return null;
        if (_kept.TryGetValue(address, out var picture))
            return picture;
        if (_asked.Add(address))
            _wanted.Add(address);
        while (_running < MaxLoading && _wanted.Count > 0)
            _ = LoadAsync();
        return null;
    }

    /// <summary>Forget everything, also what is on its way.</summary>
    public void Clear()
    {
        _open.Cancel();
        _open.Dispose();
        _open = new CancellationTokenSource();
        _running = 0;
        _wanted.Clear();
        _asked.Clear();
        _kept.Clear();
        _age.Clear();
    }

    public void Dispose() => Clear();

    /// <summary>The address when it is one of YouTube's picture servers, over HTTPS.</summary>
    internal static Uri? Allowed(string address) =>
        Uri.TryCreate(address, UriKind.Absolute, out var uri) && uri.Scheme == Uri.UriSchemeHttps
        && uri.IsDefaultPort && uri.UserInfo.Length == 0
        && Hosts.Any(host => uri.IdnHost == host || uri.IdnHost.EndsWith("." + host, StringComparison.Ordinal))
            ? uri : null;

    private async Task LoadAsync()
    {
        var open = _open.Token;
        _running++;
        while (!open.IsCancellationRequested && _wanted.Count > 0)
        {
            string address = _wanted[^1];
            _wanted.RemoveAt(_wanted.Count - 1);
            byte[]? picture = null;
            try
            {
                picture = await _download(Allowed(address)!, open);
            }
            catch (Exception e) when (e is HttpRequestException or OperationCanceledException or IOException)
            {
                // A video without a picture is still a video.
            }
            if (open.IsCancellationRequested)
                return; // Clear has started over
            _asked.Remove(address);
            if (picture is null)
                continue;
            Keep(address, picture);
            Loaded?.Invoke(address, picture);
        }
        if (!open.IsCancellationRequested)
            _running--;
    }

    private void Keep(string address, byte[] picture)
    {
        if (_kept.TryAdd(address, picture))
            _age.Enqueue(address);
        while (_age.Count > MaxKept)
            _kept.Remove(_age.Dequeue());
    }
}
