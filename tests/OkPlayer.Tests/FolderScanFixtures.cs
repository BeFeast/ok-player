using System.Diagnostics;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>A folder on the real disk, removed without following the links in it.</summary>
internal sealed class TempFolder : IDisposable
{
    public string Path { get; } =
        System.IO.Path.Combine(Real(System.IO.Path.GetTempPath()), $"okplayer-scan-{Guid.NewGuid():N}");

    private readonly List<string> _junctions = [];

    public TempFolder() => Directory.CreateDirectory(Path);

    public string this[string name] =>
        System.IO.Path.Combine(Path, name.Replace('/', System.IO.Path.DirectorySeparatorChar));

    public void Touch(params string[] names)
    {
        foreach (string name in names)
        {
            Directory.CreateDirectory(System.IO.Path.GetDirectoryName(this[name])!);
            File.WriteAllText(this[name], "x");
        }
    }

    /// <summary>A linked folder that needs no privilege: a junction on Windows, a symbolic link elsewhere.</summary>
    public void LinkFolder(string name, string target)
    {
        Directory.CreateDirectory(System.IO.Path.GetDirectoryName(this[name])!);
        if (!OperatingSystem.IsWindows())
        {
            Directory.CreateSymbolicLink(this[name], target);
            return;
        }
        _junctions.Add(this[name]);
        using var mklink = Process.Start(new ProcessStartInfo("cmd.exe", $"/c mklink /J \"{this[name]}\" \"{target}\"")
        {
            CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
        })!;
        mklink.WaitForExit();
        Assert.True(mklink.ExitCode == 0, mklink.StandardError.ReadToEnd());
    }

    public void Dispose()
    {
        // A recursive delete fails on a junction, so the junctions go first.
        foreach (string junction in _junctions)
            Directory.Delete(junction);
        Directory.Delete(Path, recursive: true);
    }

    // The temp folder may itself be a link, and the scan reports real paths.
    private static string Real(string path) =>
        new DirectoryInfo(System.IO.Path.TrimEndingDirectorySeparator(path)).ResolveLinkTarget(true)?.FullName ?? path;
}

/// <summary>A file system in memory, in which links lead anywhere, fail or never answer.</summary>
internal sealed class FakeFolderFiles : IFolderFiles, IDisposable
{
    private static readonly string Top = OperatingSystem.IsWindows() ? @"C:\fake" : "/fake";
    private readonly Dictionary<string, List<FolderEntry>> _folders = new();
    private readonly Dictionary<string, (string Target, string? Server)> _links = new();
    private readonly Dictionary<string, Exception> _faults = new();
    private readonly HashSet<string> _silent = new();
    private readonly Dictionary<string, int> _slow = new();
    private readonly Dictionary<string, Location> _places = new();
    private readonly ManualResetEventSlim _wake = new();
    private int _asked;

    /// <summary>How many calls reached a silent place.</summary>
    public int AskedSilent => Volatile.Read(ref _asked);
    /// <summary>The servers of connected network drives.</summary>
    public string[] Connected { get; set; } = [];
    /// <summary>Called for each folder that is listed.</summary>
    public Action<string>? Listing { get; set; }

    public string this[string name] => Path.Combine(Top, name.Replace('/', Path.DirectorySeparatorChar));

    public FolderScan Scan(int patienceMs = 150) => new()
    {
        Files = this, Patience = new Patience(),
        RootPatience = TimeSpan.FromMilliseconds(patienceMs), LinkPatience = TimeSpan.FromMilliseconds(patienceMs),
    };

    public FakeFolderFiles Folder(string name, params string[] files)
    {
        var entries = Entries(name);
        entries.AddRange(files.Select(file => new FolderEntry(this[name + "/" + file], EntryKind.File)));
        int slash = name.LastIndexOf('/');
        if (slash > 0 && Entries(name[..slash]).All(entry => entry.Path != this[name]))
            Entries(name[..slash]).Add(new FolderEntry(this[name], EntryKind.Folder));
        return this;
    }

    public FakeFolderFiles Link(string name, string target, string? server = null)
    {
        Entries(name[..name.LastIndexOf('/')]).Add(new FolderEntry(this[name], EntryKind.Link));
        _links[this[name]] = (this[target], server);
        return this;
    }

    public FakeFolderFiles Fail(string name, Exception fault) { _faults[this[name]] = fault; return this; }
    /// <summary>Nothing is there any more, as when a disk was unplugged. What <see cref="Fail"/> says is the reason.</summary>
    public void Forget(string name) => _folders.Remove(this[name]);
    /// <summary>Answers only after this time, like a disk that has to start.</summary>
    public FakeFolderFiles Slow(string name, int ms) { _slow[this[name]] = ms; return this; }
    /// <summary>What is under this name is on its own disk, or on a share written as <c>\\server\share</c>.</summary>
    public FakeFolderFiles On(string root, string name)
    {
        _places[this[name]] = new Location(root, root.StartsWith(@"\\"));
        return this;
    }
    public FakeFolderFiles Silence(string name) { _silent.Add(this[name]); return this; }
    public void Wake() { _silent.Clear(); _wake.Set(); }
    public void Dispose() => _wake.Set();

    private List<FolderEntry> Entries(string name) =>
        _folders.TryGetValue(this[name], out var entries) ? entries : _folders[this[name]] = [];

    private void Answer(string path)
    {
        if (_slow.TryGetValue(path, out int ms)) Thread.Sleep(ms);
        if (!_silent.Contains(path)) return;
        Interlocked.Increment(ref _asked);
        _wake.Wait();
    }

    public IEnumerable<FolderEntry> List(string folder)
    {
        Listing?.Invoke(folder);
        Answer(folder);
        foreach (FolderEntry entry in _folders[folder])
            yield return entry;
        if (_faults.TryGetValue(folder, out var fault))
            throw fault;
    }

    public Location Where(string path) =>
        _places.Where(place => FolderScan.IsUnder(path, place.Key)).OrderBy(place => place.Key.Length)
            .Select(place => place.Value).LastOrDefault(new Location("main", false));

    public Location Target(string link) => !_links.TryGetValue(link, out var to) ? Where(link)
        : to.Server is null ? Where(to.Target) : new Location($@"\\{to.Server}\share", true);

    public IEnumerable<string> ConnectedServers() => Connected;

    public LinkTarget Follow(string path, Func<string, bool> mayAsk)
    {
        if (ShellLink.IsShortcut(path) && NetworkPath.Server(Target(path).Root) is { } server && !mayAsk(server))
            throw new ServerNotAskedException(server);
        Answer(path);
        if (_faults.TryGetValue(path, out var fault) && !_folders.ContainsKey(path))
            throw fault;
        if (_links.TryGetValue(path, out var link))
            path = link.Target;
        return _folders.ContainsKey(path)
            ? new LinkTarget(TargetKind.Folder, path, path)
            : new LinkTarget(TargetKind.File, path, path);
    }
}
