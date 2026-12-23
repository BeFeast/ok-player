using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core.Music;

/// <summary>The covers of the albums on screen. Each album is looked up once, also when it has no picture, and again
/// only when a scan found its first file changed. All calls come from one thread; the pictures are made there too.</summary>
/// <typeparam name="T">A loaded picture.</typeparam>
/// <param name="beside">Finds a picture beside a song. It must not open files that are not on this computer.</param>
/// <param name="inside">Takes the picture out of a song and leaves it in a file. Needs an engine.</param>
/// <param name="load">Loads a picture that was found.</param>
/// <param name="isPrivate">Nothing may be written to disk now.</param>
public sealed class AlbumCovers<T>(Func<string, Task<string?>> beside, Func<string, Task<string?>> inside,
                                   Func<string, T> load, Func<bool> isPrivate) where T : class
{
    private sealed class Album(MusicSong first)
    {
        public MusicSong First { get; } = first;
        public Task<T?>? Beside { get; set; }
        public bool LookedInside { get; set; }
        public T? Picture { get; set; }
    }

    private readonly Dictionary<string, Album> _albums = new(StringComparer.Ordinal);
    private readonly SemaphoreSlim _besideGate = new(3), _insideGate = new(1);
    private bool _closed;

    /// <summary>The wait before a song is opened, so that albums passed with the arrow keys are left alone.</summary>
    internal Func<Task> Settle { get; init; } = () => Task.Delay(200);

    /// <summary>The picture, if it was found already.</summary>
    public T? Known(MusicGroup album) => Of(album).Picture;

    /// <summary>The picture beside the songs of an album in the list.</summary>
    public Task<T?> BesideAsync(MusicGroup album) => BesideAsync(Of(album));

    /// <summary>The picture of the album the user opened, also from inside its first song.</summary>
    /// <param name="stillOpen">Asked again after each wait.</param>
    public async Task<T?> OpenAsync(MusicGroup album, Func<bool> stillOpen)
    {
        Album found = Of(album);
        if (await BesideAsync(found) is { } picture)
            return picture;
        if (found.LookedInside || !MayTakeFrom(found.First))
            return found.Picture;
        await Settle();
        if (!stillOpen())
            return null;
        await _insideGate.WaitAsync();
        try
        {
            // The scan may be old: Windows can have taken the file off this computer since. A slow disk may take its time.
            if (found.LookedInside || !await Task.Run(() => MusicScanner.IsOnThisComputer(found.First.Path)))
                return found.Picture;
            // The waits may have been long: the album was passed, or a private session began.
            if (_closed || !stillOpen() || !MayTakeFrom(found.First))
                return found.Picture;
            string? path = await inside(found.First.Path);
            found.LookedInside = true;
            return found.Picture = path is null ? null : load(path);
        }
        finally { _insideGate.Release(); }
    }

    /// <summary>Start nothing more.</summary>
    public void Close() => _closed = true;

    private bool MayTakeFrom(MusicSong song) => !isPrivate() && song.OnThisComputer;

    private Task<T?> BesideAsync(Album album) => album.Beside ??= LookBesideAsync(album);

    private async Task<T?> LookBesideAsync(Album album)
    {
        await _besideGate.WaitAsync();
        try
        {
            return !_closed && await beside(album.First.Path) is { } path ? album.Picture = load(path) : null;
        }
        finally { _besideGate.Release(); }
    }

    private Album Of(MusicGroup group)
    {
        MusicSong first = group.Songs[0];
        if (!_albums.TryGetValue(group.Id, out Album? album) || !SameFile(album.First, first))
            _albums[group.Id] = album = new Album(first);
        return album;
    }

    private static bool SameFile(MusicSong a, MusicSong b) =>
        a.Path == b.Path && a.Size == b.Size && a.ModifiedUtc == b.ModifiedUtc && a.OnThisComputer == b.OnThisComputer;
}
