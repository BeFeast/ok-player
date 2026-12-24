using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>What a command line asks the player to open, and how (PRD §13.1). The same for the launch that starts the
/// player and for one that finds it running.</summary>
/// <param name="File">A URL or the full path of a file; null when there is nothing to open.</param>
/// <param name="Resume">The second to start at. 0 means the beginning; null leaves it to History.</param>
/// <param name="Sub">The subtitle track, -1 for none, null when not named.</param>
/// <param name="Audio">The audio track, by the same rule.</param>
/// <param name="Named">The command line names something to open, even if it is not there.</param>
public sealed record LaunchTarget(string? File, double? Resume = null, int? Sub = null, int? Audio = null, bool Named = false)
{
    /// <param name="args">The arguments, without the program.</param>
    /// <param name="exists">Whether a file is there. Never asked about a URL or a network path: a server that does not
    /// answer would hold up the start for a minute, and libmpv reports what it cannot open.</param>
    public static LaunchTarget Of(IReadOnlyList<string> args, Func<string, bool>? exists = null)
    {
        var (files, resume, sub, audio) = LaunchArgs.Parse(args);
        foreach (string file in files)
            if (Openable(file, exists ?? System.IO.File.Exists) is { } found)
                return new(found, resume, sub, audio, Named: true);
        return new(null, Named: files.Count > 0);
    }

    /// <summary>The same for the whole command line of another start of this program, which may name the program
    /// first: by its path, or as it was typed.</summary>
    /// <param name="program">The path of this program.</param>
    public static LaunchTarget OfCommandLine(
        IReadOnlyList<string> commandLine, string program, Func<string, bool>? exists = null) =>
        Of(commandLine.Where((arg, index) => !string.Equals(arg, program, StringComparison.OrdinalIgnoreCase)
            && !(index == 0 && IsNameOf(program, arg))).ToArray(), exists);

    /// <summary>The arguments with the full path in place of every relative name of a file that is there, or null when
    /// there is none. Only the process that was started knows the folder such a name is meant in.</summary>
    public static IReadOnlyList<string>? WithFullPaths(IReadOnlyList<string> args, Func<string, bool>? exists = null)
    {
        var (files, _, _, _) = LaunchArgs.Parse(args);
        var full = new Dictionary<string, string>();
        foreach (string file in files)
            if (!IsUrl(file) && !Path.IsPathFullyQualified(file)
                && Openable(file, exists ?? System.IO.File.Exists) is { } found)
                full[file] = found;
        return full.Count == 0 ? null : args.Select(arg => full.GetValueOrDefault(arg, arg)).ToArray();
    }

    private static string? Openable(string file, Func<string, bool> exists)
    {
        if (IsUrl(file))
            return file;
        // The full path is what History and every later start know the file by.
        string path;
        try { path = Path.GetFullPath(file); }
        catch (Exception e) when (e is ArgumentException or NotSupportedException or IOException) { return null; }
        return NetworkPath.IsNetwork(path) || exists(path) ? path : null;
    }

    private static bool IsUrl(string file) => file.Contains("://", StringComparison.Ordinal);

    private static bool IsNameOf(string program, string typed)
    {
        string name = typed[(typed.LastIndexOfAny(['\\', '/']) + 1)..];
        string own = program[(program.LastIndexOfAny(['\\', '/']) + 1)..];
        return own.Length > 0 && (string.Equals(name, own, StringComparison.OrdinalIgnoreCase)
            || string.Equals(name + ".exe", own, StringComparison.OrdinalIgnoreCase));
    }
}

/// <summary>Brings what later launches ask for to the window. One may arrive, on any thread, while the window is still
/// being built; it waits then, complete with its place and tracks.</summary>
public sealed class LaunchHandoff
{
    private readonly object _lock = new();
    private Action<LaunchTarget>? _open;
    private LaunchTarget? _waiting;

    /// <summary>Another launch arrived. Without a file it only brings the window forward, which a window that is being
    /// built does anyway.</summary>
    public void Arrived(LaunchTarget launch)
    {
        Action<LaunchTarget>? open;
        lock (_lock)
        {
            open = _open;
            if (open is null && launch.File is not null)
                _waiting = launch;
        }
        open?.Invoke(launch);
    }

    /// <summary>The window is there. What waited is opened now, and what comes later at once.</summary>
    /// <param name="open">Called on the thread of the launch.</param>
    public void Ready(Action<LaunchTarget> open)
    {
        LaunchTarget? waiting;
        lock (_lock)
        {
            _open = open;
            (waiting, _waiting) = (_waiting, null);
        }
        if (waiting is not null)
            open(waiting);
    }
}
