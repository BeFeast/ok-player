using System.Diagnostics;
using System.IO.Compression;
using System.Security.Cryptography;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>The player's own yt-dlp and Deno, installed by the real library from a folder of release files.</summary>
public sealed class YouTubeToolsTests : IDisposable
{
    /// <summary>Only a step that never happens uses this up.</summary>
    private static readonly TimeSpan Limit = TimeSpan.FromSeconds(60);

    private readonly string _root = Directory.CreateTempSubdirectory("okp-tools-").FullName;
    private readonly List<string> _log = [];
    private readonly string _data, _release;

    public YouTubeToolsTests()
    {
        _data = Directory.CreateDirectory(Path.Combine(_root, "Данные")).FullName;
        _release = Directory.CreateDirectory(Path.Combine(_root, "release")).FullName;
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    private bool _automatic = true;

    private YouTubeTools Tools => new(_data, () => _automatic, _log.Add, _release);

    /// <summary>A program that answers <c>--version</c>, on Windows a copy of the command processor.</summary>
    private static byte[] Program => OperatingSystem.IsWindows()
        ? File.ReadAllBytes(Path.Combine(Environment.SystemDirectory, "cmd.exe"))
        : "#!/bin/sh\nexit 0\n"u8.ToArray();

    /// <summary>Publish both programs under the names the core asks for on this system.</summary>
    private void Publish(bool wrongSum = false)
    {
        string system = OperatingSystem.IsWindows() ? "win" : "linux";
        string yt = $"yt-dlp_{system}.zip";
        string deno = OperatingSystem.IsWindows() ? "deno-x86_64-pc-windows-msvc.zip" : "deno-x86_64-unknown-linux-gnu.zip";
        Zip(yt, OperatingSystem.IsWindows() ? "yt-dlp.exe" : "yt-dlp_linux");
        Zip(deno, OperatingSystem.IsWindows() ? "deno.exe" : "deno");
        File.WriteAllText(Path.Combine(_release, "SHA2-256SUMS"), $"{Sum(yt)}  {yt}\n");
        File.WriteAllText(Path.Combine(_release, deno + ".sha256sum"), $"{Sum(deno)}  {deno}\n");

        string Sum(string name) => wrongSum ? new string('0', 64)
            : Convert.ToHexStringLower(SHA256.HashData(File.ReadAllBytes(Path.Combine(_release, name))));
    }

    private void Zip(string name, string program)
    {
        using var zip = ZipFile.Open(Path.Combine(_release, name), ZipArchiveMode.Create);
        var entry = zip.CreateEntry(program);
        entry.ExternalAttributes = Convert.ToInt32("100755", 8) << 16;
        using var stream = entry.Open();
        stream.Write(Program);
    }

    private YouTubeToolPaths Settled()
    {
        var clock = Stopwatch.StartNew();
        while (true)
        {
            var paths = Tools.Paths();
            Assert.NotNull(paths);
            if (!paths.Updating)
                return paths;
            Assert.True(clock.Elapsed < Limit, "The check never ended.");
            Thread.Sleep(5);
        }
    }

    private static bool OnX64 => System.Runtime.InteropServices.RuntimeInformation.ProcessArchitecture
        == System.Runtime.InteropServices.Architecture.X64;

    [Fact]
    public void A_check_brings_both_programs_and_says_where_they_are()
    {
        if (OperatingSystem.IsMacOS() || !OnX64)
            return; // the release files here are named for the systems the tests run on
        Publish();
        Assert.Equal(new YouTubeToolPaths(null, null, Updating: false), Tools.Paths());

        Tools.Check();
        var paths = Settled();

        Assert.StartsWith(Path.Combine(_data, "tools", "yt-dlp"), paths.YtDlp);
        Assert.StartsWith(Path.Combine(_data, "tools", "deno"), paths.Deno);
        Assert.Equal(Program, File.ReadAllBytes(paths.YtDlp!));
        Assert.Equal(Program, File.ReadAllBytes(paths.Deno!));
        Assert.Empty(_log);
    }

    [Fact]
    public void A_wrong_checksum_and_a_missing_release_leave_the_installed_programs_in_use()
    {
        Tools.Check(); // nothing is published, as without a network
        Assert.Equal(new YouTubeToolPaths(null, null, Updating: false), Settled());

        Publish(wrongSum: true);
        Tools.Check(refused: true);
        Assert.Equal(new YouTubeToolPaths(null, null, Updating: false), Settled());
        Assert.Empty(_log);
    }

    [Fact]
    public void While_updates_are_off_nothing_is_downloaded_and_only_the_bundled_programs_are_used()
    {
        if (OperatingSystem.IsMacOS() || !OnX64)
            return; // as above
        Publish();
        _automatic = false;
        Tools.Check();
        Tools.Check(refused: true); // YouTube refused a video: no reason to go against the setting
        Assert.Null(Tools.Paths());
        _automatic = true;
        Assert.Equal(new YouTubeToolPaths(null, null, Updating: false), Settled());
        Assert.False(Directory.Exists(Path.Combine(_data, "tools")), "Something was looked for.");

        Tools.Check();
        Assert.NotNull(Settled().YtDlp);
        _automatic = false; // the copy is there, and is no longer kept up to date
        Assert.Null(Tools.Paths());
        Assert.Empty(_log);
    }

    [Fact]
    public void A_folder_the_core_cannot_take_is_said_once_and_names_no_copy()
    {
        var tools = new YouTubeTools("relative", () => true, _log.Add);
        tools.Check();
        Assert.Null(tools.Paths());
        Assert.Single(_log);
    }
}
