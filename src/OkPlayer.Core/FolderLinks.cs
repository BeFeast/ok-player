using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.IO.Enumeration;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace OkPlayer.Core;

internal enum EntryKind { File, Folder, Link }

/// <summary>One name in a listed folder. A link is not followed to find out what it is.</summary>
internal readonly record struct FolderEntry(string Path, EntryKind Kind);

internal enum TargetKind { File, Folder, Other }

/// <summary>What a link leads to. <paramref name="Identity"/> is the same for every way to reach one place.</summary>
internal readonly record struct LinkTarget(TargetKind Kind, string Path, string Identity);

/// <summary>The disk or share that a path is on. All its folders are awake or silent together.</summary>
internal readonly record struct Location(string Root, bool IsServer);

/// <summary>A shortcut names a server that may not be asked. Nothing was sent to it.</summary>
internal sealed class ServerNotAskedException(string server) : Exception($"Not asked: {server}");

/// <summary>The file system as the folder scan sees it. Reading a folder or a link can block for as long as a disk
/// or server does, so <see cref="FolderScan"/> only does it on threads it can abandon.</summary>
internal interface IFolderFiles
{
    /// <summary>The entries of one folder, streamed. Throws when the folder cannot be read.</summary>
    IEnumerable<FolderEntry> List(string folder);

    /// <summary>Where a path is, from its text alone.</summary>
    Location Where(string path);

    /// <summary>Where a link leads (or a plain path is). Reads the link only.</summary>
    Location Target(string link);

    /// <summary>The servers of the network drives that are connected now.</summary>
    IEnumerable<string> ConnectedServers();

    /// <summary>Follow a link (or confirm a plain path) to its end. Throws when nothing answers there. A shortcut
    /// to a server is followed only when <paramref name="mayAsk"/> agrees: whoever made the shortcut chose the
    /// server, and Windows signs in to it on the first look.</summary>
    LinkTarget Follow(string path, Func<string, bool> mayAsk);
}

/// <summary>Symbolic links, NTFS junctions and <c>.lnk</c> shortcuts on the real file system.</summary>
internal sealed class RealFolderFiles : IFolderFiles
{
    public static readonly RealFolderFiles Instance = new();

    // Hidden and system entries stay in, as they always were for a dropped folder.
    private static readonly EnumerationOptions Everything = new()
    {
        AttributesToSkip = 0, IgnoreInaccessible = false, RecurseSubdirectories = false,
    };

    public IEnumerable<FolderEntry> List(string folder)
    {
        using IEnumerator<FolderEntry> entries = Entries(folder);
        while (true)
        {
            try
            {
                if (!entries.MoveNext())
                    yield break;
            }
            catch (Exception e) when (IsDriveGone(e, folder)) { throw new DriveNotFoundException(e.Message); }
            yield return entries.Current;
        }
    }

    /// <summary>"Not found" on a drive that is not plugged in, or not any more, is not a deleted folder or a dead
    /// link.</summary>
    private static bool IsDriveGone(Exception fault, string path) =>
        fault is FileNotFoundException or DirectoryNotFoundException &&
        Path.GetPathRoot(Path.GetFullPath(path)) is { } root && !Directory.Exists(root);

    private static IEnumerator<FolderEntry> Entries(string folder)
    {
        // Opening the folder already fails when it is not there.
        try { return Enumerate(folder).GetEnumerator(); }
        catch (Exception e) when (IsDriveGone(e, folder)) { throw new DriveNotFoundException(e.Message); }
    }

    private static FileSystemEnumerable<FolderEntry> Enumerate(string folder) =>
        new FileSystemEnumerable<FolderEntry>(folder, (ref FileSystemEntry entry) =>
        {
            string path = entry.ToSpecifiedFullPath();
            if ((entry.Attributes & FileAttributes.ReparsePoint) != 0 && IsLink(path))
                return new FolderEntry(path, EntryKind.Link);
            if (entry.IsDirectory)
                return new FolderEntry(path, EntryKind.Folder);
            return new FolderEntry(path, ShellLink.IsShortcut(path) ? EntryKind.Link : EntryKind.File);
        }, Everything);

    /// <summary>Files that a cloud service keeps online are reparse points too, but lead nowhere else.</summary>
    private static bool IsLink(string path)
    {
        try { return new FileInfo(path).LinkTarget is not null; }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return true; } // Follow says why
    }

    public Location Where(string path)
    {
        string root = Path.GetPathRoot(path) ?? path;
        return new Location(OperatingSystem.IsWindows() ? root.ToUpperInvariant() : root, NetworkPath.IsNetwork(path));
    }

    public Location Target(string link)
    {
        try
        {
            string? target = ShellLink.IsShortcut(link) && !Directory.Exists(link)
                ? ShellLink.Read(link)?.Path : new FileInfo(link).LinkTarget;
            if (!string.IsNullOrEmpty(target) && !string.IsNullOrEmpty(Path.GetPathRoot(target)))
                return Where(target);
        }
        // Follow meets the same fault and reports it.
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException) { }
        return Where(link);
    }

    public IEnumerable<string> ConnectedServers()
    {
        if (!OperatingSystem.IsWindows())
            yield break;
        for (char letter = 'A'; letter <= 'Z'; letter++)
        {
            var remote = new StringBuilder(1024);
            int length = remote.Capacity;
            // Fails for a drive that is remembered but not connected. Asks this computer only.
            if (WNetGetConnectionW($"{letter}:", remote, ref length) == 0 &&
                NetworkPath.Server(remote.ToString()) is { Length: > 0 } server)
                yield return server;
        }
    }

    public LinkTarget Follow(string path, Func<string, bool> mayAsk)
    {
        string target = path;
        if (ShellLink.IsShortcut(path) && !Directory.Exists(path))
        {
            if (ShellLink.Read(path) is not { } shortcut)
                return new LinkTarget(TargetKind.Other, path, path);
            // A desktop is full of shortcuts to programs. They need no look at the disk.
            if (!shortcut.IsFolder && !MediaFormats.IsMedia(shortcut.Path))
                return new LinkTarget(TargetKind.Other, shortcut.Path, shortcut.Path);
            if (NetworkPath.Server(shortcut.Path) is { } server && !mayAsk(server))
                throw new ServerNotAskedException(server);
            target = shortcut.Path;
        }
        FileAttributes attributes;
        try
        {
            target = FinalTarget(target);
            attributes = File.GetAttributes(target); // throws with the reason when nothing is there
        }
        catch (Exception e) when (IsDriveGone(e, target))
        {
            throw new DriveNotFoundException(e.Message);
        }
        return new LinkTarget(
            (attributes & FileAttributes.Directory) != 0 ? TargetKind.Folder : TargetKind.File,
            target, Identity(target));
    }

    private static string FinalTarget(string path)
    {
        string full = Path.GetFullPath(path);
        if (IsRoot(full))
            return full; // Windows cannot look up a drive or share by name, and neither can be a link
        // Asked with an extended path, .NET answers with one. Otherwise it cuts four characters off the answer,
        // which leaves "UNC\server\share" of a share.
        string? target = new FileInfo(OperatingSystem.IsWindows() ? NetworkPath.Extended(full) : full)
            .ResolveLinkTarget(returnFinalTarget: true)?.FullName;
        if (target is not null)
            target = NetworkPath.Plain(target);
        // A volume mounted in a folder has no other path than that folder.
        return target is null || target.Contains("Volume{", StringComparison.OrdinalIgnoreCase) ? full : target;
    }

    /// <summary>True for a drive (<c>D:\</c>) or a share (<c>\\server\share</c>) itself.</summary>
    internal static bool IsRoot(string full) =>
        Path.TrimEndingDirectorySeparator(full).Length <= Path.TrimEndingDirectorySeparator(Path.GetPathRoot(full)!).Length;

    /// <summary>The path with every link in it followed.</summary>
    private static string Identity(string path)
    {
        if (OperatingSystem.IsWindows())
            return WindowsIdentity(path);
        string done = Path.GetPathRoot(path)!;
        foreach (string part in path[done.Length..].Split('/', StringSplitOptions.RemoveEmptyEntries))
        {
            string next = Path.Combine(done, part);
            string? target = new FileInfo(next).ResolveLinkTarget(returnFinalTarget: true)?.FullName;
            done = target is null ? next : Identity(target);
        }
        return done;
    }

    private static string WindowsIdentity(string path)
    {
        const uint shareAll = 7, openExisting = 3, backupSemantics = 0x02000000;
        // No access is asked for: only the name is read, also of a folder that may not be opened.
        using SafeFileHandle handle = CreateFileW(NetworkPath.Extended(path), 0, shareAll, 0, openExisting, backupSemantics, 0);
        if (handle.IsInvalid)
        {
            int code = Marshal.GetHRForLastWin32Error(); // before anything else calls Windows
            throw new IOException($"Could not open the target: {new Win32Exception(code & 0xFFFF).Message}", code);
        }
        var name = new StringBuilder(1024);
        uint length = GetFinalPathNameByHandleW(handle, name, (uint)name.Capacity, 0);
        if (length > name.Capacity)
        {
            name.Capacity = (int)length;
            length = GetFinalPathNameByHandleW(handle, name, length, 0);
        }
        return length == 0 ? path : name.ToString(); // a volume without a drive letter has no such name
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, ExactSpelling = true)]
    private static extern SafeFileHandle CreateFileW(string name, uint access, uint share, nint security,
        uint disposition, uint flags, nint template);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, ExactSpelling = true)]
    private static extern uint GetFinalPathNameByHandleW(SafeFileHandle file, StringBuilder path, uint length, uint flags);

    [DllImport("mpr.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern int WNetGetConnectionW(string drive, StringBuilder remote, ref int length);
}
