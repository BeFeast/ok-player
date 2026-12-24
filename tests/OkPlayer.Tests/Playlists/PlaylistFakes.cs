using OkPlayer.Core.Ffi;

namespace OkPlayer.Tests.Playlists;

/// <summary>Keeps playlists in memory with the refusals of the shared core that matter to the shell.</summary>
internal sealed class FakeLibrary : IPlaylistLibrary
{
    private readonly Lock _gate = new();
    private List<SavedPlaylist> _saved = [];

    public IReadOnlyList<SavedPlaylist> Saved { get { lock (_gate) return [.. _saved]; } }

    /// <summary>What every request but <see cref="RefusedEntries"/> fails with.</summary>
    public PlaylistLibraryError? Failure { get; set; }

    /// <summary>Called when a request that writes begins, on its thread.</summary>
    public Action? Writing { get; set; }

    public int Loads { get; private set; }

    private static bool Storable(PlaylistEntry entry) => Plain(entry.Label)
        && (entry.Source is not PlaylistSource.Local file || (file.Path.StartsWith('/') && !file.Path.StartsWith("//") && Plain(file.Path)));

    private static bool Plain(string text) => text.Trim().Length is > 0 and <= 512 && !text.Contains("://") && !text.Contains("token=");

    public IReadOnlyList<SavedPlaylist> Load()
    {
        Check();
        Loads++;
        return Saved;
    }

    public Guid SaveOriginal(string label, string url) => Add(label, new PlaylistContent.Original(url));

    public Guid SaveSnapshot(string label, IReadOnlyList<PlaylistEntry> entries)
    {
        if (entries.Count == 0 || RefusedEntries(entries).Count > 0)
            throw new PlaylistLibraryException(PlaylistLibraryError.InvalidInput);
        return Add(label, new PlaylistContent.Snapshot([.. entries]));
    }

    public void ReplaceSnapshot(Guid id, IReadOnlyList<PlaylistEntry> entries) =>
        Edit(id, playlist => playlist with { Content = new PlaylistContent.Snapshot([.. entries]) });

    public void Rename(Guid id, string label) => Edit(id, playlist => playlist with { Label = Name(label) });

    public void Remove(Guid id) => Edit(id, _ => null);

    public IReadOnlyList<int> RefusedEntries(IReadOnlyList<PlaylistEntry> entries) =>
        [.. Enumerable.Range(0, entries.Count).Where(i => !Storable(entries[i]))];

    private Guid Add(string label, PlaylistContent content)
    {
        Writing?.Invoke();
        Check();
        var playlist = new SavedPlaylist(Guid.NewGuid(), Name(label), content);
        lock (_gate)
            _saved.Add(playlist);
        return playlist.Id;
    }

    private void Edit(Guid id, Func<SavedPlaylist, SavedPlaylist?> change)
    {
        Writing?.Invoke();
        Check();
        lock (_gate)
        {
            if (_saved.All(playlist => playlist.Id != id))
                throw new PlaylistLibraryException(PlaylistLibraryError.Missing);
            _saved = [.. _saved.Select(playlist => playlist.Id == id ? change(playlist) : playlist).OfType<SavedPlaylist>()];
        }
    }

    private static string Name(string label) =>
        Plain(label) ? label : throw new PlaylistLibraryException(PlaylistLibraryError.InvalidInput);

    private void Check()
    {
        if (Failure is { } failure)
            throw new PlaylistLibraryException(failure);
    }
}
