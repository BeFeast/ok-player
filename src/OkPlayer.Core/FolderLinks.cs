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

/// <summary>The file system as the folder scan sees it. <see cref="List"/> and <see cref="Follow"/> can block for
/// as long as a disk or server does, so <see cref="FolderScan"/> only calls them on threads it can abandon.</summary>
internal interface IFolderFiles
{
    /// <summary>The entries of one folder, streamed. Throws when the folder cannot be read.</summary>
    IEnumerable<FolderEntry> List(string folder);

    /// <summary>The server a link names, or null for a local target. Reads the link only.</summary>
    string? Server(string link);

    /// <summary>Follow a link (or confirm a plain path) to its end. Throws when nothing answers there.</summary>
    LinkTarget Follow(string path);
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

    public IEnumerable<FolderEntry> List(string folder) =>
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

    public string? Server(string link)
    {
        try
        {
            string? target = ShellLink.IsShortcut(link) ? ShellLink.Read(link)?.Path : new FileInfo(link).LinkTarget;
            return target is not null && NetworkPath.IsNetwork(target) ? Path.GetPathRoot(target) : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException)
        {
            return null; // Follow meets the same fault and reports it
        }
    }

    public LinkTarget Follow(string path)
    {
        string target = path;
        if (ShellLink.IsShortcut(path) && !Directory.Exists(path))
        {
            if (ShellLink.Read(path) is not { } shortcut)
                return new LinkTarget(TargetKind.Other, path, path);
            // A desktop is full of shortcuts to programs. They need no look at the disk.
            if (!shortcut.IsFolder && !MediaFormats.IsMedia(shortcut.Path))
                return new LinkTarget(TargetKind.Other, shortcut.Path, shortcut.Path);
            target = shortcut.Path;
        }
        FileAttributes attributes;
        try
        {
            target = FinalTarget(target);
            attributes = File.GetAttributes(target); // throws with the reason when nothing is there
        }
        // "Not found" on a drive that is not plugged in is not a dead link.
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException &&
            Path.GetPathRoot(Path.GetFullPath(target)) is { } root && !Directory.Exists(root))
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
        string? target = new FileInfo(full).ResolveLinkTarget(returnFinalTarget: true)?.FullName;
        // A volume mounted in a folder has no other path than that folder.
        return target is null || target.Contains("Volume{", StringComparison.OrdinalIgnoreCase) ? full : target;
    }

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
        using SafeFileHandle handle = CreateFileW(path, 0, shareAll, 0, openExisting, backupSemantics, 0);
        if (handle.IsInvalid)
            throw new IOException($"Could not open the target: {new Win32Exception().Message}",
                Marshal.GetHRForLastWin32Error());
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
}
