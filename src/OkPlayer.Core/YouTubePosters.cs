namespace OkPlayer.Core;

/// <summary>The picture of a YouTube video for Home and History, kept as a file.</summary>
public sealed class YouTubePosters
{
    // The first is there only for videos in HD.
    private static readonly string[] Names = ["hq720.jpg", "mqdefault.jpg"];

    private readonly Func<Uri, CancellationToken, Task<byte[]>> _download;

    public YouTubePosters() : this(YouTubePictures.DownloadAsync) { }

    internal YouTubePosters(Func<Uri, CancellationToken, Task<byte[]>> download) => _download = download;

    /// <summary>Have the picture of a video at <paramref name="file"/>. False when there is none now.</summary>
    /// <param name="watchUrl">The history key of the video.</param>
    /// <param name="accept">Looks at a downloaded picture; one that it refuses is not kept, and the next one is
    /// tried.</param>
    public async Task<bool> SaveAsync(string watchUrl, string file, Func<string, Task<bool>>? accept = null,
        CancellationToken cancel = default)
    {
        if (YouTubeLink.Classify(watchUrl, out var link) != YouTubeLinkKind.Video)
            return false;
        try
        {
            if (File.Exists(file))
                return true;
            foreach (string name in Names)
            {
                if (await FetchAsync(new Uri($"https://i.ytimg.com/vi/{link!.VideoId}/{name}"), cancel) is not { } picture)
                    continue;
                string staged = $"{file}.{Guid.NewGuid():N}.tmp";
                try
                {
                    await File.WriteAllBytesAsync(staged, picture, cancel);
                    if (accept is not null && !await accept(staged))
                        continue;
                    File.Move(staged, file, overwrite: true);
                    return true;
                }
                finally { File.Delete(staged); } // gone already when it was moved
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Home shows its gradient.
        }
        return false;
    }

    private async Task<byte[]?> FetchAsync(Uri address, CancellationToken cancel)
    {
        try
        {
            byte[] picture = await _download(address, cancel);
            return picture is [0xFF, 0xD8, 0xFF, ..] ? picture : null; // a JPEG
        }
        catch (Exception e) when (e is HttpRequestException or OperationCanceledException && !cancel.IsCancellationRequested)
        {
            return null;
        }
    }
}
