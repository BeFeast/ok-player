using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Links on the real disk: junctions and shortcuts made by Windows there, symbolic links elsewhere.</summary>
public class FolderLinksOnDiskTests : IDisposable
{
    private readonly TempFolder _disk = new();

    public void Dispose() => _disk.Dispose();

    private FolderScanResult Scan(string name) => new FolderScan { Patience = new Patience() }.Run([_disk[name]]);
    private string[] Paths(params string[] names) => names.Select(name => _disk[name]).ToArray();

    [Fact]
    public void ALinkedFolder_IsReadThroughToItsRealFiles()
    {
        _disk.Touch("films/a.mkv", "nas/Фильмы/b.mkv", "nas/Фильмы/sub/c.mkv");
        _disk.LinkFolder("films/link", _disk["nas/Фильмы"]);

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv", "nas/Фильмы/b.mkv", "nas/Фильмы/sub/c.mkv"), result.Media.Select(item => item.Path));
        Assert.Equal(Paths("films/a.mkv", "films/link/b.mkv", "films/link/sub/c.mkv"), result.Media.Select(item => item.ShownPath));
        Assert.True(result.Complete);
    }

    [Fact]
    public void ADroppedLink_OpensItsFolder()
    {
        _disk.Touch("nas/b.mkv");
        _disk.LinkFolder("link", _disk["nas"]);

        Assert.Equal(Paths("nas/b.mkv"), Scan("link").Media.Select(item => item.Path));
    }

    [Fact]
    public void LinksInACircle_End()
    {
        _disk.Touch("a/a.mkv", "b/b.mkv");
        _disk.LinkFolder("a/to-b", _disk["b"]);
        _disk.LinkFolder("b/to-a", _disk["a"]);
        _disk.LinkFolder("b/chain", _disk["a/to-b"]);
        // Back into the tree by a path that itself goes through a link.
        _disk.LinkFolder("b/twisted", _disk["a/to-b/to-a"]);

        var result = Scan("a");

        Assert.Equal(Paths("a/a.mkv", "b/b.mkv"), result.Media.Select(item => item.Path));
        Assert.Empty(result.Skipped);
    }

    [Fact]
    public void ADeadLink_IsReported_AndTheRestIsListed()
    {
        _disk.Touch("films/a.mkv", "films/z/z.mkv", "gone/x.mkv");
        _disk.LinkFolder("films/dead", _disk["gone"]);
        Directory.Delete(_disk["gone"], recursive: true);

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv", "films/z/z.mkv"), result.Media.Select(item => item.Path));
        Assert.Equal(new SkippedLink("dead", LinkProblem.Missing), Assert.Single(result.Skipped));
    }

    [Fact]
    public void ADamagedShortcut_IsLeftOut()
    {
        _disk.Touch("films/a.mkv", "films/empty.lnk");
        File.WriteAllBytes(_disk["films/noise.lnk"], Enumerable.Range(0, 4096).Select(i => (byte)(i * 7)).ToArray());

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv"), result.Media.Select(item => item.Path));
        Assert.True(result.Complete);
    }

    [WindowsFact]
    public void AShortcutMadeByWindows_LeadsToItsFolderOrVideo()
    {
        _disk.Touch("films/a.mkv", "nas/Фильмы 映画/b.mkv", "nas/one.mkv", "nas/tool.exe");
        Shortcut("films/Server.lnk", _disk["nas/Фильмы 映画"]);
        Shortcut("films/One - Shortcut.lnk", _disk["nas/one.mkv"]);
        Shortcut("films/Tool.lnk", _disk["nas/tool.exe"]);
        Shortcut("films/Dead.lnk", _disk["nas/never"]);
        Shortcut("films/Back.lnk", _disk["films"]);

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv", "nas/one.mkv", "nas/Фильмы 映画/b.mkv"), result.Media.Select(item => item.Path));
        Assert.Equal(_disk["films/Server/b.mkv"], result.Media[2].ShownPath);
        Assert.All(result.Skipped, link => Assert.Equal(new SkippedLink("Dead", LinkProblem.Missing), link));
    }

    [WindowsFact]
    public void AShortcutToAServer_KeepsItsSharePath()
    {
        // Every Windows shares its drives with administrators under this name; whether it opens does not matter.
        Shortcut("Share.lnk", @"\\localhost\C$\Windows");

        Assert.Equal(@"\\localhost\C$\Windows", ShellLink.Read(_disk["Share.lnk"])?.Path, ignoreCase: true);
    }

    [WindowsFact]
    public void ALinkToADriveThatIsNotThere_IsNotConnected()
    {
        string drive = "QRSTUVWXYZ".First(letter => !Directory.Exists($@"{letter}:\")) + ":";
        _disk.Touch("films/a.mkv", "stick/Films/b.mkv");
        Run("subst.exe", $"{drive} \"{_disk["stick"]}\"");
        try
        {
            Shortcut("films/usb.lnk", $@"{drive}\Films");
            Assert.Equal(2, Scan("films").Media.Count);
        }
        finally { Run("subst.exe", $"{drive} /d"); }

        var result = Scan("films");

        Assert.Single(result.Media);
        Assert.Equal(new SkippedLink("usb", LinkProblem.NotConnected), Assert.Single(result.Skipped));
    }

    [Fact]
    public void ADriveItself_IsOpened()
    {
        string root = Path.GetPathRoot(_disk.Path)!;

        var target = RealFolderFiles.Instance.Follow(root, _ => false);

        Assert.Equal((TargetKind.Folder, root), (target.Kind, target.Path));
    }

    [WindowsFact]
    public void ADroppedDrive_AndAShortcutToIt_AreListed()
    {
        string drive = "QRSTUVWXYZ".First(letter => !Directory.Exists($@"{letter}:\")) + ":";
        _disk.Touch("films/a.mkv", "stick/b.mkv", "stick/Films/c.mkv");
        Run("subst.exe", $"{drive} \"{_disk["stick"]}\"");
        try
        {
            Shortcut("films/usb.lnk", $@"{drive}\");

            var dropped = new FolderScan { Patience = new Patience() }.Run([$@"{drive}\"]);
            Assert.Empty(dropped.Skipped);
            Assert.Equal(new[] { $@"{drive}\b.mkv", $@"{drive}\Films\c.mkv" }, dropped.Media.Select(item => item.Path));
            Assert.Equal(3, Scan("films").Media.Count);
        }
        finally { Run("subst.exe", $"{drive} /d"); }
    }

    [WindowsFact]
    public void AShareItself_IsNotTakenForAMissingFile()
    {
        // Every Windows has this share. It opens for administrators; others are refused, which is an answer too.
        var result = new FolderScan { Patience = new Patience(), MaxDepth = 0 }.Run([@"\\localhost\C$"]);

        Assert.DoesNotContain(result.Skipped, link => link.Problem is LinkProblem.Missing or LinkProblem.NotConnected);
    }

    [Theory]
    [InlineData(true, @"D:\")]
    [InlineData(true, @"\\nas\video")]
    [InlineData(true, @"\\nas\video\")]
    [InlineData(false, @"D:\Films")]
    [InlineData(false, @"\\nas\video\Films")]
    public void DrivesAndShares_AreRoots(bool expected, string path)
    {
        if (OperatingSystem.IsWindows())
            Assert.Equal(expected, RealFolderFiles.IsRoot(path));
    }

    [Fact]
    public void AShortcutInADroppedFolder_ToAnUnknownServer_IsNotFollowed()
    {
        _disk.Touch("films/a.mkv");
        File.WriteAllBytes(_disk["films/extras.lnk"],
            ShellLinkTests.Build(ShellLinkTests.ShareInfo(@"\\localhost\okp-none", "x"), folder: true));

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv"), result.Media.Select(item => item.Path));
        Assert.Equal(new SkippedLink("extras", LinkProblem.OtherServer), Assert.Single(result.Skipped));
        Assert.Equal("“extras” leads to another server. Drop it by itself to open it", FolderDrop.Describe(result));
        // Dropped by itself it is asked for, and has no such share.
        Assert.NotEqual(LinkProblem.OtherServer, Assert.Single(Scan("films/extras.lnk").Skipped).Problem);
    }

    [Fact]
    public void AVeryLongPath_IsRead()
    {
        string deep = string.Join('/', Enumerable.Repeat(new string('d', 60), 6));
        _disk.Touch($"{deep}/a.mkv");
        _disk.LinkFolder("films/link", _disk[deep.Split('/')[0]]);

        Assert.True(_disk[deep].Length > 300);
        Assert.Equal(Paths($"{deep}/a.mkv"), Scan(deep).Media.Select(item => item.Path));
        Assert.Equal(Paths($"{deep}/a.mkv"), Scan("films").Media.Select(item => item.Path));
    }

    [WindowsFact]
    public void AMissingTarget_KeepsItsErrorCode()
    {
        // The code of "not found" must survive the making of the message.
        var fault = Assert.ThrowsAny<IOException>(() => RealFolderFiles.Instance.Follow(_disk["never"], _ => false));
        Assert.Contains((uint)fault.HResult, new[] { 0x80070002, 0x80070003 });
    }

    [WindowsFact]
    public void AFolderOnADriveThatIsGone_IsNotADeletedFolder()
    {
        var used = DriveInfo.GetDrives().Select(drive => char.ToUpperInvariant(drive.Name[0])).ToHashSet();
        char free = Enumerable.Range('D', 'Z' - 'D' + 1).Select(letter => (char)letter).First(letter => !used.Contains(letter));

        Assert.Throws<DriveNotFoundException>(() => RealFolderFiles.Instance.List($@"{free}:\films").Count());
        Assert.Throws<DirectoryNotFoundException>(() => RealFolderFiles.Instance.List(_disk["never"]).Count());
    }

    /// <summary>Runs where links may be made and this computer's own share opens: for an administrator.</summary>
    [SymbolicLinkFact]
    public void ASymbolicLinkToAShare_KeepsItsSharePath()
    {
        if (!OperatingSystem.IsWindows())
            return;
        _disk.Touch("nas/b.mkv");
        string share = @"\\localhost\" + _disk["nas"].Replace(":", "$");
        if (!Directory.Exists(share))
            return;
        Directory.CreateSymbolicLink(_disk["films"], share);

        Assert.Equal(share + @"\b.mkv", Assert.Single(Scan("films").Media).Path, ignoreCase: true);
    }

    [WindowsFact]
    public void AFolderThatWindowsRefuses_IsReportedAsDenied()
    {
        _disk.Touch("films/a.mkv", "private/p.mkv");
        _disk.LinkFolder("films/private", _disk["private"]);
        Run("icacls.exe", $"\"{_disk["private"]}\" /deny *S-1-1-0:(RD)");
        try
        {
            var result = Scan("films");

            Assert.Equal(Paths("films/a.mkv"), result.Media.Select(item => item.Path));
            Assert.Equal(new SkippedLink("private", LinkProblem.Denied), Assert.Single(result.Skipped));
        }
        finally { Run("icacls.exe", $"\"{_disk["private"]}\" /remove:d *S-1-1-0"); }
    }

    [WindowsFact]
    public void TheSymbolicLinkThatEveryWindowsHas_IsFollowed()
    {
        // "All Users" leads to ProgramData. Making such a link needs a privilege, reading it does not.
        string users = Path.GetDirectoryName(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile))!;
        string link = Path.Combine(users, "All Users");
        string data = Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData);

        Assert.Contains(new FolderEntry(link, EntryKind.Link), RealFolderFiles.Instance.List(users));
        var target = RealFolderFiles.Instance.Follow(link, _ => false);
        Assert.Equal((TargetKind.Folder, data), (target.Kind, target.Path));
        Assert.Equal(RealFolderFiles.Instance.Follow(data, _ => false).Identity, target.Identity);
    }

    [SymbolicLinkFact]
    public void SymbolicLinks_ToFoldersAndVideos_AreFollowed()
    {
        _disk.Touch("films/a.mkv", "nas/b.mkv", "nas/one.mkv");
        Directory.CreateSymbolicLink(_disk["films/relative"], Path.Combine("..", "nas"));
        File.CreateSymbolicLink(_disk["films/one.mkv"], _disk["nas/one.mkv"]);
        File.CreateSymbolicLink(_disk["films/dead.mkv"], _disk["nas/never.mkv"]);
        Directory.CreateSymbolicLink(_disk["films/circle1"], _disk["films/circle2"]);
        Directory.CreateSymbolicLink(_disk["films/circle2"], _disk["films/circle1"]);

        var result = Scan("films");

        Assert.Equal(Paths("films/a.mkv", "nas/one.mkv", "nas/b.mkv"), result.Media.Select(item => item.Path));
        Assert.Equal(new[] { "circle1", "circle2", "dead.mkv" }, result.Skipped.Select(link => link.Name).Order());
    }

    private void Shortcut(string name, string target)
    {
        var link = (IShellLinkW)new ShellLinkObject();
        link.SetPath(target);
        ((IPersistFile)link).Save(_disk[name], true);
        Marshal.FinalReleaseComObject(link);
    }

    private static void Run(string program, string arguments)
    {
        using var process = Process.Start(new ProcessStartInfo(program, arguments)
            { CreateNoWindow = true, RedirectStandardOutput = true })!;
        process.StandardOutput.ReadToEnd();
        process.WaitForExit();
        Assert.Equal(0, process.ExitCode);
    }

    /// <summary>What Explorer uses for "Create shortcut".</summary>
    [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
    private class ShellLinkObject;

    [ComImport, Guid("000214F9-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellLinkW
    {
        // Only the last method is called; the others keep its place in the table.
        void GetPath(); void GetIDList(); void SetIDList(); void GetDescription(); void SetDescription();
        void GetWorkingDirectory(); void SetWorkingDirectory(); void GetArguments(); void SetArguments();
        void GetHotkey(); void SetHotkey(); void GetShowCmd(); void SetShowCmd(); void GetIconLocation();
        void SetIconLocation(); void SetRelativePath(); void Resolve();
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string path);
    }
}

public sealed class WindowsFactAttribute : FactAttribute
{
    public WindowsFactAttribute()
    {
        if (!OperatingSystem.IsWindows()) Skip = "Needs Windows";
    }
}

/// <summary>Windows allows symbolic links only to administrators and in Developer Mode.</summary>
public sealed class SymbolicLinkFactAttribute : FactAttribute
{
    public SymbolicLinkFactAttribute()
    {
        using var folder = new TempFolder();
        try { File.CreateSymbolicLink(folder["link"], folder["target"]); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { Skip = "Symbolic links are not allowed here"; }
    }
}
