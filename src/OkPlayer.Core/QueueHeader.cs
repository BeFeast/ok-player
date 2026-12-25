using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;

namespace OkPlayer.Core;

public enum QueueOriginKind
{
    /// <summary>Songs that a search found, or entries from several places.</summary>
    Mixed,
    /// <summary>A folder, also with the folders in it.</summary>
    Folder,
    /// <summary>Something with a name: an album, an artist, a list.</summary>
    Named,
}

/// <summary>What a queue was made of. It belongs to the queue (<see cref="Playlist.Origin"/>), so it waits and comes
/// back with it.</summary>
public sealed record QueueOrigin
{
    public static readonly QueueOrigin Mixed = new(QueueOriginKind.Mixed, "");
    public static readonly QueueOrigin Folder = new(QueueOriginKind.Folder, "");

    public QueueOriginKind Kind { get; }

    /// <summary>Empty unless it is <see cref="QueueOriginKind.Named"/>.</summary>
    public string Name { get; }

    private QueueOrigin(QueueOriginKind kind, string name) => (Kind, Name) = (kind, name);

    /// <summary>An album, an artist or a list. Without a name there is nothing to call it by.</summary>
    public static QueueOrigin Of(string? name) =>
        NowPlayingCaption.Clean(name) is { } clean ? new(QueueOriginKind.Named, clean) : Mixed;

    /// <summary>What can be said of entries when nobody says where they are from: whether one folder has them
    /// all.</summary>
    internal static QueueOrigin Among(IReadOnlyList<string> items) =>
        items.Count > 0 && FolderOf(items[0]) is { } folder && AllIn(folder, items) ? Folder : Mixed;

    /// <summary>What it is once <paramref name="added"/> came into the queue beside <paramref name="current"/>.</summary>
    internal QueueOrigin With(IReadOnlyList<string> added, string current)
    {
        if (added.Count == 0)
            return this;
        return Kind == QueueOriginKind.Folder && FolderOf(current) is { } folder && AllIn(folder, added) ? Folder : Mixed;
    }

    private static bool AllIn(string folder, IReadOnlyList<string> items) =>
        items.All(item => string.Equals(FolderOf(item), folder, StringComparison.OrdinalIgnoreCase));

    /// <summary>Null for an address and for a bare name.</summary>
    private static string? FolderOf(string path) =>
        path.Contains("://", StringComparison.Ordinal) || Path.GetDirectoryName(path) is not { Length: > 0 } folder
            ? null : folder;
}

/// <summary>The line over the rows of Up Next. The count is apart, so that a long name is cut and the count is
/// not.</summary>
public sealed record QueueHeader(string Title, string Count)
{
    /// <summary>All of it, for a screen reader and a tooltip.</summary>
    public string Text => Title + Count;

    /// <summary>Null when there is no list to head: nothing is queued, or one file alone.</summary>
    public static QueueHeader? For(Playlist? queue) => queue is not { Count: > 1 } ? null : new QueueHeader(
        queue.Origin.Kind switch
        {
            QueueOriginKind.Folder => "FROM THIS FOLDER",
            QueueOriginKind.Named => queue.Origin.Name,
            _ => "IN THE QUEUE",
        },
        $" \u00B7 {queue.Count}");

    /// <summary>Whether the panel has a card for what plays, above the queue. Not for a queue that only waits, such as one
    /// whose title needs its account first.</summary>
    /// <param name="title">Of what is loaded. It stays while the next entry is loading, and goes when nothing is.</param>
    public static bool HasNowPlaying(bool hasMedia, string? title) => hasMedia || !string.IsNullOrWhiteSpace(title);
}
