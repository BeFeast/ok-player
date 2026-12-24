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
    public async Task<bool> SaveAsync(string watchUrl, string file)
    {
        if (YouTubeLink.Classify(watchUrl, out var link) != YouTubeLinkKind.Video)
            return false;
        try
        {
            if (File.Exists(file))
                return true;
            foreach (string name in Names)
            {
                if (await FetchAsync(new Uri($"https://i.ytimg.com/vi/{link!.VideoId}/{name}")) is not { } picture)
                    continue;
                string staged = $"{file}.{Guid.NewGuid():N}.tmp";
                await File.WriteAllBytesAsync(staged, picture);
                File.Move(staged, file, overwrite: true);
                return true;
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Home shows its gradient.
        }
        return false;
    }

    private async Task<byte[]?> FetchAsync(Uri address)
    {
        try
        {
            byte[] picture = await _download(address, CancellationToken.None);
            return picture is [0xFF, 0xD8, 0xFF, ..] ? picture : null; // a JPEG
        }
        catch (Exception e) when (e is HttpRequestException or OperationCanceledException)
        {
            return null;
        }
    }
}
