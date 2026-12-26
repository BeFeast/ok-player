using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

public enum ScribeStage { Extracting, Uploading, Accepted, Transcribing }

/// <summary>Where a send is. <see cref="Fraction"/> counts while uploading, <see cref="Job"/> is set from
/// <see cref="ScribeStage.Accepted"/> on.</summary>
public sealed record ScribeProgress(ScribeStage Stage, double Fraction = 0, ScribeJob? Job = null);

/// <summary>An audio track of the open file, as the player lists it.</summary>
public readonly record struct ScribeAudioTrack(long Id, bool Selected, bool External);

/// <summary>
/// Send to Scribe for one local file: extract the audio, upload it, follow the job until Scribe has the
/// transcript. The extracted audio is deleted as soon as the upload ends, whatever its outcome.
/// </summary>
public sealed class ScribeSend
{
    public const string PrivateMessage = "Nothing is sent to Scribe in a private session.";
    public const string LengthMessage = "Scribe takes files from one second to four hours long.";
    public const string NoAudioMessage = "This file has no audio to transcribe.";
    public const string ExternalAudioMessage =
        "The selected audio is a separate file. Select an audio track of this file first.";

    /// <summary>Three hours at the default interval: a long file is transcribed well within it.</summary>
    private const int MaxPolls = 2160;

    private readonly ScribeClient _client;
    private readonly Func<string, CancellationToken, Task> _extract;
    private readonly Func<bool> _isPrivate;
    private readonly TimeSpan _pollInterval;

    /// <param name="extract">Writes the audio as M4A to the given path.</param>
    /// <param name="isPrivate">Asked again before each step: a private session sends nothing.</param>
    public ScribeSend(ScribeClient client, Func<string, CancellationToken, Task> extract, Func<bool> isPrivate,
        TimeSpan? pollInterval = null)
    {
        (_client, _extract, _isPrivate) = (client, extract, isPrivate);
        _pollInterval = pollInterval ?? TimeSpan.FromSeconds(5);
    }

    /// <summary>True for a path on this machine or a share; false for a stream address.</summary>
    public static bool IsLocalFile(string? path)
        => !string.IsNullOrEmpty(path) && !path.Contains("://", StringComparison.Ordinal);

    /// <summary>The position of the selected track among the audio streams of the file. mpv numbers the tracks
    /// of a file from 1 in stream order and gives added files the numbers after them.</summary>
    public static int AudioStream(IReadOnlyList<ScribeAudioTrack> tracks)
    {
        if (tracks.Any(track => track is { Selected: true, External: true }))
            throw new ScribeException(ExternalAudioMessage);
        ScribeAudioTrack[] own = tracks.Where(track => !track.External).OrderBy(track => track.Id).ToArray();
        if (own.Length == 0)
            throw new ScribeException(NoAudioMessage);
        return Math.Max(0, Array.FindIndex(own, track => track.Selected)); // audio switched off: the first one
    }

    /// <summary>ffmpeg arguments for a mono 64 kbit/s AAC copy of one audio stream: four hours stay near 115 MB.
    /// Titles and chapters are dropped, and a playlist posing as media cannot open anything but files.</summary>
    public static string FfmpegArguments(string mediaPath, int audioStream, string outputPath)
    {
        if (mediaPath.Contains('"') || outputPath.Contains('"'))
            throw new ScribeException(ScribeClient.AudioMessage);
        return "-nostdin -loglevel error -y -protocol_whitelist file "
            + $"-i \"{mediaPath}\" -map 0:a:{audioStream.ToString(CultureInfo.InvariantCulture)} "
            + $"-vn -sn -dn -map_metadata -1 -map_chapters -1 -ac 1 -c:a aac -b:a 64k -f ipod \"{outputPath}\"";
    }

    /// <summary>Run the send. Returns the job with its transcript, or the last known job when watching stopped
    /// early; Scribe goes on by itself then. Cancelling before the upload is accepted throws.</summary>
    /// <param name="unfinished">Is told which file has the audio, for a player that closes meanwhile.</param>
    public async Task<ScribeJob> RunAsync(
        double durationSeconds, string temporaryDirectory, IProgress<ScribeProgress>? progress, CancellationToken ct,
        UnfinishedFile? unfinished = null)
    {
        if (durationSeconds is not (>= 1 and <= 14_400)) // also refuses NaN
            throw new ScribeException(LengthMessage);
        RefusePrivate();

        ScribeJob job;
        string audio = Path.Combine(temporaryDirectory, $"okp-transcription-{Guid.NewGuid():N}.m4a");
        try
        {
            Directory.CreateDirectory(temporaryDirectory);
            unfinished?.Begins(audio);
            progress?.Report(new ScribeProgress(ScribeStage.Extracting));
            await _extract(audio, ct).ConfigureAwait(false);
            ct.ThrowIfCancellationRequested();
            RefusePrivate();
            progress?.Report(new ScribeProgress(ScribeStage.Uploading));
            job = await _client.UploadAsync(audio, progress is null ? null : new UploadProgress(progress), ct)
                .ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            throw new ScribeException("Could not prepare the audio for transcription.");
        }
        finally
        {
            try { File.Delete(audio); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { /* best effort */ }
        }

        progress?.Report(new ScribeProgress(ScribeStage.Accepted, 1, job));
        return await WatchAsync(job, progress, ct).ConfigureAwait(false);
    }

    private async Task<ScribeJob> WatchAsync(
        ScribeJob job, IProgress<ScribeProgress>? progress, CancellationToken ct)
    {
        for (int poll = 0; poll < MaxPolls; poll++)
        {
            if (job.Status == "failed")
                throw new ScribeException(
                    FormattableString.Invariant($"Scribe job {job.Id} failed. Check it in Scribe."));
            if (job.TranscriptId is not null || job.Status == "done")
                return job;
            progress?.Report(new ScribeProgress(ScribeStage.Transcribing, 1, job));
            try
            {
                await Task.Delay(_pollInterval, ct).ConfigureAwait(false);
                if (_isPrivate())
                    return job;
                job = await _client.JobAsync(job.Id, ct).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                return job;
            }
            catch (ScribeException)
            {
                // A dropped connection does not end the job; ask again on the next turn.
            }
        }
        return job;
    }

    private void RefusePrivate()
    {
        if (_isPrivate())
            throw new ScribeException(PrivateMessage);
    }

    private sealed class UploadProgress(IProgress<ScribeProgress> target) : IProgress<double>
    {
        private int _percent = -1;

        public void Report(double value)
        {
            int percent = (int)(value * 100);
            if (percent == _percent)
                return; // one report per percent, not one per block
            _percent = percent;
            target.Report(new ScribeProgress(ScribeStage.Uploading, value));
        }
    }
}
