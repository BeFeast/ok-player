using System.Collections.Generic;

namespace OkPlayer.Core;

/// <summary>Names a file on Windows without the <c>..</c> steps in its path, so that it has one name however it was
/// written. Windows reads these steps as text, links included, so the disk is not asked.</summary>
internal static class ParentSteps
{
    /// <summary>The same file without <c>..</c> and with <c>\</c> between the names, as the player names what it opens. Other
    /// programs write <c>C:/films/a.mkv</c> into a playlist (#1680). Anything but a full path comes back as it is: addresses,
    /// relative paths, and <c>\\?\</c> paths, where <c>..</c> is an ordinary name.</summary>
    public static string Drop(string path)
    {
        if (path.Contains("://"))
            return path;
        string text = path.Replace('/', '\\');
        int root = RootLength(text);
        string[] parts = text[root..].Split('\\');
        if (root == 0 || (text == path && System.Array.IndexOf(parts, "..") < 0))
            return path;
        var kept = new List<string>();
        foreach (string part in parts)
        {
            if (part == "..")
            {
                if (kept.Count > 0) // nothing lies above the drive or the share
                    kept.RemoveAt(kept.Count - 1);
            }
            else if (part.Length > 0 && part != ".")
                kept.Add(part);
        }
        return text[..root] + string.Join('\\', kept);
    }

    /// <summary>The length of <c>C:\</c> or <c>\\server\share\</c>, or 0 for any other start.</summary>
    private static int RootLength(string path)
    {
        if (path.Length > 2 && char.IsAsciiLetter(path[0]) && path[1] == ':' && path[2] == '\\')
            return 3;
        if (path.Length < 4 || !path.StartsWith(@"\\", System.StringComparison.Ordinal) ||
            path[2] is '?' or '.' && path[3] == '\\')
            return 0;
        int server = path.IndexOf('\\', 2);
        int share = server > 2 ? path.IndexOf('\\', server + 1) : -1;
        return share > server + 1 ? share + 1 : 0;
    }
}
