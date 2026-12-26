using System;
using System.Threading.Tasks;

namespace OkPlayer.Core.Music;

/// <summary>The cover of the song that plays. A note stands in for it until the picture is there to be shown, and for good
/// when there is none or it cannot be read. All calls come from one thread.</summary>
/// <typeparam name="T">A picture that is decoded.</typeparam>
/// <param name="find">The file with the cover of a song, or null.</param>
/// <param name="renew">The same, made anew because the first could not be read.</param>
/// <param name="decode">The picture in a file, or null when it cannot be read.</param>
/// <param name="show">Show this picture, or the note for null.</param>
public sealed class SongCover<T>(Func<string, Task<string?>> find, Func<string, Task<string?>> renew,
                                 Func<string, Task<T?>> decode, Action<T?> show) where T : class
{
    private int _turn;

    /// <summary>The song whose cover is shown or looked for.</summary>
    public string? Song { get; private set; }

    /// <summary>Another song plays, or none.</summary>
    public async Task ChangeAsync(string? song)
    {
        int turn = ++_turn;
        Song = song;
        show(null);
        if (song is null || await find(song) is not { } file || turn != _turn)
            return;
        T? picture = await decode(file);
        if (picture is null && turn == _turn && await renew(song) is { } again && turn == _turn)
            picture = await decode(again);
        if (picture is not null && turn == _turn)
            show(picture);
    }
}
