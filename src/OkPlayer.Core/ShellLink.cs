using System;
using System.Buffers.Binary;
using System.IO;
using System.Text;

namespace OkPlayer.Core;

/// <summary>Reads where a Windows shortcut (<c>.lnk</c>) leads, from its bytes alone ([MS-SHLLINK]). The shell's
/// own resolver is not used on purpose: it searches the disk for a moved target, may show a dialog and waits for
/// a server that is away. Nothing here touches the target.</summary>
public static class ShellLink
{
    /// <summary>What the shortcut says about its target when it was made. It may have changed since.</summary>
    public readonly record struct Target(string Path, bool IsFolder);

    /// <summary>Real shortcuts are a few kilobytes; anything larger is not one worth reading.</summary>
    public const int MaxBytes = 1 << 20;

    private const int HeaderSize = 0x4C;
    private const uint HasIdList = 0x1, HasLinkInfo = 0x2, HasName = 0x4, HasRelativePath = 0x8,
        HasWorkingDir = 0x10, HasArguments = 0x20, HasIconLocation = 0x40, IsUnicode = 0x80, ForceNoLinkInfo = 0x100;
    private const uint EnvironmentBlock = 0xA0000001;
    private static readonly Guid LinkClass = new("00021401-0000-0000-C000-000000000046");

    public static bool IsShortcut(string path) => path.EndsWith(".lnk", StringComparison.OrdinalIgnoreCase);

    /// <summary>The target of the shortcut at <paramref name="path"/>, or null when it does not lead to a file
    /// or folder (a web address, a Control Panel page). Throws like any file read.</summary>
    public static Target? Read(string path)
    {
        using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        if (file.Length is < HeaderSize or > MaxBytes)
            return null;
        var data = new byte[file.Length];
        file.ReadExactly(data);
        return Parse(data, Path.GetDirectoryName(path));
    }

    /// <summary>Parse the bytes of a shortcut kept in <paramref name="folder"/>. Damaged input gives null.</summary>
    public static Target? Parse(ReadOnlySpan<byte> data, string? folder)
    {
        try { return ParseCore(data, folder); }
        // Every offset in the file is untrusted, and slicing checks each one.
        catch (Exception e) when (e is ArgumentException or OverflowException) { return null; }
    }

    private static Target? ParseCore(ReadOnlySpan<byte> data, string? folder)
    {
        if (U32(data, 0) != HeaderSize || new Guid(data.Slice(4, 16)) != LinkClass)
            return null;
        uint flags = U32(data, 0x14);
        bool isFolder = (U32(data, 0x18) & (uint)FileAttributes.Directory) != 0;
        int at = HeaderSize;
        if ((flags & HasIdList) != 0)
            at = checked(at + 2 + U16(data, at));

        string? path = null;
        if ((flags & HasLinkInfo) != 0)
        {
            int size = checked((int)U32(data, at));
            if ((flags & ForceNoLinkInfo) == 0)
                path = FromLinkInfo(data.Slice(at, size));
            at = checked(at + size);
        }

        string? relative = null;
        foreach (uint part in new[] { HasName, HasRelativePath, HasWorkingDir, HasArguments, HasIconLocation })
        {
            if ((flags & part) == 0)
                continue;
            int bytes = U16(data, at) * ((flags & IsUnicode) != 0 ? 2 : 1);
            ReadOnlySpan<byte> text = data.Slice(at + 2, bytes);
            if (part == HasRelativePath)
                relative = ((flags & IsUnicode) != 0 ? Encoding.Unicode : Ansi).GetString(text);
            at += 2 + bytes;
        }

        if (!Absolute(path))
            path = FromEnvironmentBlock(data[at..]);
        if (!Absolute(path) && !string.IsNullOrEmpty(relative) && !string.IsNullOrEmpty(folder))
            path = Path.GetFullPath(Path.Combine(folder, relative));
        return Absolute(path) ? new Target(path!, isFolder) : null;
    }

    /// <summary>LinkInfo holds the local path, or the share plus the rest of the path for a server.</summary>
    private static string? FromLinkInfo(ReadOnlySpan<byte> info)
    {
        uint header = U32(info, 4), flags = U32(info, 8);
        bool unicode = header >= 0x24;
        string suffix = unicode && U32(info, 0x20) is > 0 and var wide
            ? Wide(info, wide) : Narrow(info, U32(info, 0x18));
        if ((flags & 1) != 0)
        {
            string root = unicode && U32(info, 0x1C) is > 0 and var wideRoot
                ? Wide(info, wideRoot) : Narrow(info, U32(info, 0x10));
            return Join(root, suffix);
        }
        if ((flags & 2) == 0)
            return null;
        ReadOnlySpan<byte> share = info[checked((int)U32(info, 0x14))..];
        uint name = U32(share, 8);
        return Join(name > 0x14 ? Wide(share, U32(share, 0x14)) : Narrow(share, name), suffix);
    }

    private static string? FromEnvironmentBlock(ReadOnlySpan<byte> blocks)
    {
        while (blocks.Length >= 8 && U32(blocks, 0) is >= 8 and var size)
        {
            if (U32(blocks, 4) == EnvironmentBlock)
            {
                // A server must not learn the user's variables, so a network path is taken as it is written.
                string written = Wide(blocks, 8 + 260), expanded = Environment.ExpandEnvironmentVariables(written);
                return NetworkPath.Server(written) is null && NetworkPath.Server(expanded) is null ? expanded : written;
            }
            blocks = blocks[checked((int)size)..];
        }
        return null;
    }

    private static string Join(string root, string suffix) =>
        suffix.Length == 0 ? root : root.EndsWith('\\') ? root + suffix : root + '\\' + suffix;

    /// <summary>A drive or share path, whichever system parses it.</summary>
    private static bool Absolute(string? path) =>
        path is { Length: >= 3 } &&
        (path.StartsWith(@"\\", StringComparison.Ordinal) || (char.IsAsciiLetter(path[0]) && path[1] == ':') ||
         Path.IsPathFullyQualified(path));

    private static uint U32(ReadOnlySpan<byte> data, int at) => BinaryPrimitives.ReadUInt32LittleEndian(data[at..]);
    private static int U16(ReadOnlySpan<byte> data, int at) => BinaryPrimitives.ReadUInt16LittleEndian(data[at..]);

    private static string Narrow(ReadOnlySpan<byte> data, uint at)
    {
        data = data[checked((int)at)..];
        int end = data.IndexOf((byte)0);
        return Ansi.GetString(end < 0 ? data : data[..end]);
    }

    private static string Wide(ReadOnlySpan<byte> data, uint at)
    {
        data = data[checked((int)at)..];
        int end = 0;
        while (end + 1 < data.Length && (data[end] | data[end + 1]) != 0)
            end += 2;
        return Encoding.Unicode.GetString(data[..end]);
    }

    /// <summary>The system's ANSI code page, which .NET does not offer without the provider.</summary>
    private static readonly Encoding Ansi =
        CodePagesEncodingProvider.Instance.GetEncoding(0) ?? Encoding.Latin1;
}
