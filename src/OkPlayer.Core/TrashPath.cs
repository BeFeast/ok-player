using System;
using System.Linq;

namespace OkPlayer.Core;

/// <summary>Whether a remembered path names one certain file, for the disk and for the shell of Windows alike. Goes by
/// the text alone.</summary>
public static class TrashPath
{
    /// <returns><see cref="TrashProblem.NotLocal"/>, <see cref="TrashProblem.NotFullPath"/>,
    /// <see cref="TrashProblem.OddName"/>, or null.</returns>
    public static TrashProblem? ProblemOf(string path)
    {
        if (path.Contains("://", StringComparison.Ordinal))
            return TrashProblem.NotLocal;
        bool verbatim = path.StartsWith(@"\\?\", StringComparison.Ordinal);
        string rest = verbatim ? path[4..] : path.Replace('/', '\\');
        if (rest.StartsWith(@"\\.\", StringComparison.Ordinal) || rest.StartsWith(@"\??\", StringComparison.Ordinal)
            || rest.StartsWith(@"\\?\", StringComparison.Ordinal)) // written with slashes the other way
            return TrashProblem.OddName;
        if (rest.Length > 2 && char.IsAsciiLetter(rest[0]) && rest[1] == ':' && rest[2] == '\\')
            rest = rest[3..];
        else if (verbatim ? rest.Contains('\\') && !rest.StartsWith('\\') : rest.StartsWith(@"\\", StringComparison.Ordinal))
            rest = rest.TrimStart('\\'); // a share, or a volume without a letter
        else
            return TrashProblem.NotFullPath; // film.mkv, C:film.mkv, \film.mkv: it depends on where the player runs

        string[] names = rest.Split('\\');
        return names.Any(name => IsOdd(name, verbatim)) ? TrashProblem.OddName : null;
    }

    /// <summary>Windows changes such a name on the way, or takes it for something else than a file.</summary>
    private static bool IsOdd(string name, bool verbatim)
    {
        if (name is "" or "." or "..")
            return verbatim; // steps that everybody reads alike, except behind \\?\, where they are names
        return name[^1] is '.' or ' ' || name.IndexOfAny([':', '/', '*', '?', '"', '<', '>', '|']) >= 0 || IsDevice(name);
    }

    /// <summary>NUL, COM1 and the like, which older Windows finds in every folder and with any extension.</summary>
    private static bool IsDevice(string name)
    {
        string stem = name.Split('.')[0].TrimEnd(' ').ToUpperInvariant();
        return stem is "CON" or "PRN" or "AUX" or "NUL"
            || (stem.Length == 4 && (stem[..3] is "COM" or "LPT") && (stem[3] is (>= '1' and <= '9') or '¹' or '²' or '³'));
    }
}
