using System;
using System.Collections.Generic;
using System.IO;
using System.Threading;
using System.Threading.Tasks;

namespace OkPlayer.Core;

/// <summary>Runs ffmpeg to its end, handing over each line of its standard output. Throws when ffmpeg fails, and
/// on cancellation only once the process is gone, so that its files can be deleted.</summary>
public delegate Task FfmpegRun(IReadOnlyList<string> arguments, Action<string> onOutput, CancellationToken ct);

public sealed record ClipRequest(
    string Source, double SourceDuration, ClipRange Range, ClipFormat Format, bool Audio, string Destination);

public readonly record struct ClipProgress(double Fraction, bool Verifying);

public sealed record ClipResult(string Path, double Duration);

/// <summary>An export that did not happen; the message is for the viewer.</summary>
public sealed class ClipExportException(string message, Exception? inner = null) : Exception(message, inner);

/// <summary>
/// Exports one clip. ffmpeg writes to a new file next to the destination; that file takes the final name only
/// after it was decoded and found to be as long as asked. Any other outcome deletes it.
/// </summary>
public static class ClipExportJob
{
    private const double VerifyingFraction = 0.98;

    /// <param name="unfinished">Is told which file is being made, for a player that closes meanwhile.</param>
    public static async Task<ClipResult> RunAsync(
        ClipRequest request, FfmpegRun ffmpeg, IProgress<ClipProgress>? progress, CancellationToken ct,
        UnfinishedFile? unfinished = null)
    {
        ct.ThrowIfCancellationRequested();
        if (ClipExport.SourceProblem(request.Source, request.SourceDuration, ffmpegAvailable: true) is { } unusable)
            throw new ClipExportException(unusable);
        ClipCheck check = ClipExport.Check(request.Range.Start, request.Range.End, request.SourceDuration);
        if (check.Range is not { } range)
            throw new ClipExportException(check.Problem);

        string? staging = null;
        try
        {
            string source = Path.GetFullPath(request.Source); // never an option or a protocol to ffmpeg
            if (!File.Exists(source))
                throw new ClipExportException("The media file is no longer there.");
            if (ClipExport.DestinationProblem(source, request.Destination, request.Format) is { } problem)
                throw new ClipExportException(problem);

            string candidate = Path.Combine(Path.GetDirectoryName(request.Destination)!,
                $".ok-player-clip-{Guid.NewGuid():N}.partial.{ClipExport.Extension(request.Format)}");
            unfinished?.Begins(candidate);
            new FileStream(candidate, FileMode.CreateNew, FileAccess.Write).Dispose();
            staging = candidate; // ours from here on

            int percent = -1;
            await ffmpeg(
                ClipExport.EncodeArguments(source, range, request.Format, request.Audio, staging),
                line =>
                {
                    if (ClipExport.ProgressSeconds(line) is not { } seconds)
                        return;
                    double fraction = Math.Clamp(seconds / range.Duration, 0, VerifyingFraction);
                    if ((int)(fraction * 100) == percent)
                        return;
                    percent = (int)(fraction * 100);
                    progress?.Report(new ClipProgress(fraction, Verifying: false));
                },
                ct).ConfigureAwait(false);
            ct.ThrowIfCancellationRequested();

            progress?.Report(new ClipProgress(VerifyingFraction, Verifying: true));
            double actual = 0;
            await ffmpeg(ClipExport.ProbeArguments(staging),
                line => actual = ClipExport.ProgressSeconds(line) ?? actual, ct).ConfigureAwait(false);
            if (!ClipExport.IsExpectedDuration(range.Duration, actual))
                throw new ClipExportException(FormattableString.Invariant(
                    $"The clip came out {actual:0.00} s long instead of {range.Duration:0.00} s, so it was not saved."));

            ct.ThrowIfCancellationRequested();
            if (Path.Exists(request.Destination)) // appeared while encoding
                throw new ClipExportException(ClipExport.ExistsMessage);
            File.Move(staging, request.Destination, overwrite: false); // and refuses one appearing right now
            staging = null;
            return new ClipResult(request.Destination, actual);
        }
        catch (Exception ex) when (ex is not (OperationCanceledException or ClipExportException))
        {
            throw new ClipExportException(ex.Message, ex);
        }
        finally
        {
            if (staging is not null)
                await DeleteAsync(staging).ConfigureAwait(false);
        }
    }

    // A virus scanner or a sync client can hold a fresh file for a moment.
    private static async Task DeleteAsync(string path)
    {
        for (int attempt = 0; attempt < 10; attempt++)
        {
            try
            {
                File.Delete(path);
                return;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                await Task.Delay(100).ConfigureAwait(false);
            }
        }
    }
}
