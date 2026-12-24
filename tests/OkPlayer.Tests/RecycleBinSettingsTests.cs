using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using System.Security.Cryptography;
using Microsoft.Win32;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>For a Windows that is thrown away afterwards: the test changes how its Recycle Bin is set up. The CI job says
/// so with OKP_THROWAWAY_WINDOWS=1; on the computer of a viewer these tests are skipped.</summary>
public sealed class ThrowawayWindowsFactAttribute : FactAttribute
{
    public ThrowawayWindowsFactAttribute()
    {
        if (!OperatingSystem.IsWindows() || Environment.GetEnvironmentVariable("OKP_THROWAWAY_WINDOWS") != "1")
            Skip = "Changes the settings of Windows: only with OKP_THROWAWAY_WINDOWS=1";
    }
}

/// <summary>Real files and a real Recycle Bin that is off, too small, or not there: no file may be lost, and Windows
/// asks nothing. <see cref="RecycleBin.Recycle"/> looks at the file itself, and once more when the shell is about to
/// delete it. The job also takes these looks out, one by one, to see that each of them holds the file. The shell
/// remembers the settings of the bin, so the job runs each test in a process of its own.</summary>
[SupportedOSPlatform("windows")]
public sealed class RecycleBinSettingsTests(Xunit.Abstractions.ITestOutputHelper output) : IDisposable
{
    private const string Volumes = @"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\";

    private const string Policies = @"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

    private readonly TempFolder _disk = new();
    private readonly List<Exception> _failures = new();
    private readonly List<Action> _undo = new();

    private RecycleBin Bin => new(_failures.Add);

    public void Dispose()
    {
        foreach (Action undo in Enumerable.Reverse(_undo))
            undo();
        _disk.Dispose();
    }

    [ThrowawayWindowsFact]
    public void ABinThatIsOff_IsSeen()
    {
        string film = Film(_disk["film.mkv"]);
        Set(film, "NukeOnDelete", 1);
        Refused(film, TrashProblem.BinOff);
    }

    [ThrowawayWindowsFact]
    public void ABinThatIsOff_LosesNothing_WhenTheCallerDidNotLook()
    {
        string film = Film(_disk["film.mkv"]);
        Set(film, "NukeOnDelete", 1);
        StaysWhenTheCallerDidNotLook(film);
    }

    [ThrowawayWindowsFact]
    public void ABinSwitchedOffByAPolicy_LosesNothing()
    {
        string film = Film(_disk["film.mkv"]);
        SetValue(Policies, "NoRecycleFiles", 1);
        Refused(film, TrashProblem.BinOff);
        StaysWhenTheCallerDidNotLook(film);
    }

    [ThrowawayWindowsFact]
    public void AFileLargerThanTheBin_IsSeen()
    {
        string film = Film(_disk["film.mkv"], megabytes: 8);
        Set(film, "MaxCapacity", 2);
        Refused(film, TrashProblem.TooBig);
    }

    [ThrowawayWindowsFact]
    public void AFileLargerThanTheBin_IsNotLost_WhenTheCallerDidNotLook()
    {
        string film = Film(_disk["film.mkv"], megabytes: 8);
        Set(film, "MaxCapacity", 2);
        StaysWhenTheCallerDidNotLook(film);
    }

    /// <summary>One percent of the small drive.</summary>
    [ThrowawayWindowsFact]
    public void AFileLargerThanAPolicyAllows_IsSeen_AndStays()
    {
        string film = Film(Path.Combine(Drive, "film.mkv"), megabytes: 8);
        SetValue(Policies, "RecycleBinSize", 1);
        Refused(film, TrashProblem.TooBig);
        StaysWhenTheCallerDidNotLook(film);
    }

    [ThrowawayWindowsFact]
    public void AFileThatAPolicyAllows_ComesBack()
    {
        string film = Film(Path.Combine(Drive, "film.mkv"));
        SetValue(Policies, "RecycleBinSize", 1);
        ComesBack(film);
    }

    /// <summary>The shell puts its own limit in place of one like that before it asks whether the file may go. So a file
    /// that nobody looked at before goes to the bin.</summary>
    [ThrowawayWindowsFact]
    public void ALimitThatMakesNoSense_LosesNothing()
    {
        string film = Film(_disk["film.mkv"]), before = Sum(film);
        Set(film, "MaxCapacity", "much");
        Refused(film, TrashProblem.BinOff);
        if (Recycle(film) == RecycleResult.InBin)
            Restore(film);
        Assert.Equal(before, Sum(film));
    }

    [ThrowawayWindowsFact]
    public void APolicyThatMakesNoSense_LosesNothing()
    {
        string film = Film(_disk["film.mkv"]);
        SetValue(Policies, "RecycleBinSize", "much");
        Refused(film, TrashProblem.BinOff);
        StaysWhenTheCallerDidNotLook(film);
    }

    /// <summary>Another file has the name by the time the first one is to go.</summary>
    [ThrowawayWindowsFact]
    public void AFileThatWasReplaced_Stays_AndSoDoesTheOther()
    {
        string film = Film(_disk["film.mkv"]), first = Sum(film);
        FileIdentity? asked = Bin.Look(film).File;
        Assert.NotNull(asked);
        File.Move(film, _disk["aside.mkv"]);
        string second = Sum(Film(film));

        Assert.Equal(RecycleResult.NotMoved, Recycle(film, asked)); // also when only the last look finds it out

        Assert.Equal((first, second), (Sum(_disk["aside.mkv"]), Sum(film)));
    }

    /// <summary>The same while the question is open.</summary>
    [ThrowawayWindowsFact]
    public async Task AFileThatIsReplacedDuringTheQuestion_Stays_AndSoDoesTheOther()
    {
        string film = Film(_disk["film.mkv"]), first = Sum(film), second = "";
        var trash = new HistoryTrash(Bin, _ => HistoryEditResult.Done, _ => null);

        TrashOutcome outcome = await trash.MoveAsync(film, () =>
        {
            File.Move(film, _disk["aside.mkv"]);
            second = Sum(Film(film));
            return Task.FromResult(true);
        });

        output.WriteLine($"{outcome}");
        Assert.Equal(new TrashOutcome(TrashEnd.Refused, TrashProblem.Replaced), outcome);
        Assert.Equal((first, second), (Sum(_disk["aside.mkv"]), Sum(film)));
    }

    /// <summary>A volume of its own, given by the job in OKP_TRASH_DRIVE: a file stands where its Recycle Bin would
    /// be.</summary>
    [ThrowawayWindowsFact]
    public void ADriveThatCannotHaveABin_LosesNothing()
    {
        string blocker = Path.Combine(Drive, "$RECYCLE.BIN");
        if (Directory.Exists(blocker))
        {
            new DirectoryInfo(blocker).Attributes = FileAttributes.Normal;
            Directory.Delete(blocker, recursive: true);
        }
        File.WriteAllText(blocker, "");
        _undo.Add(() => File.Delete(blocker));
        string film = Film(Path.Combine(Drive, "film.mkv"));
        output.WriteLine($"Look: {Bin.Look(film)}");
        StaysWhenTheCallerDidNotLook(film);
    }

    /// <summary>The same volume as Windows made it.</summary>
    [ThrowawayWindowsFact]
    public void ANewDrive_HasABin()
    {
        string film = Film(Path.Combine(Drive, "film.mkv"));
        output.WriteLine($"Look: {Bin.Look(film)}");
        ComesBack(film);
    }

    [ThrowawayWindowsFact]
    public void ANetworkPath_IsRefused_AndLosesNothing_WhenTheCallerDidNotLook()
    {
        string film = Film(_disk["film.mkv"]);
        string share = @"\\localhost\" + film[0] + "$" + film[2..];
        Assert.True(File.Exists(share), "The share of the drive cannot be reached.");
        Refused(share, TrashProblem.Network);
        StaysWhenTheCallerDidNotLook(share);
        Assert.True(File.Exists(film));
    }

    [ThrowawayWindowsFact]
    public void ASymbolicLink_IsRefused_AndItsFilmStays_WhenTheCallerDidNotLook()
    {
        string film = Film(_disk["film.mkv"]), before = Sum(film), link = _disk["link.mkv"];
        File.CreateSymbolicLink(link, film);
        Refused(link, TrashProblem.Link);
        Assert.Equal(RecycleResult.NotMoved, Recycle(link));
        Assert.NotNull(new FileInfo(link).LinkTarget);
        Assert.Equal(before, Sum(film));
    }

    /// <summary>The film is really in the other folder, and it is that file which goes, to where it can be restored
    /// from.</summary>
    [ThrowawayWindowsFact]
    public void AFilmBehindAJunction_ComesBack()
    {
        Directory.CreateDirectory(_disk["real"]);
        string film = Film(_disk["real/film.mkv"]), before = Sum(film);
        using (var made = Process.Start(new ProcessStartInfo("cmd.exe", $"/c mklink /J \"{_disk["junction"]}\" \"{_disk["real"]}\""))!)
            made.WaitForExit();
        _undo.Add(() => Directory.Delete(_disk["junction"]));
        string through = _disk["junction/film.mkv"];
        Assert.True(File.Exists(through));
        output.WriteLine($"Look: {Bin.Look(through)}");
        Assert.Null(HistoryTrash.ProblemOf(Bin.Look(through)));

        Assert.Equal(RecycleResult.InBin, Recycle(through));

        Assert.False(File.Exists(film));
        Restore(film);
        Assert.Equal(before, Sum(film));
        Assert.False(Bin.Look(_disk["junction"]).Exists); // the junction itself is no file
    }

    [ThrowawayWindowsFact]
    public void AFile_ComesBack()
    {
        string film = Film(_disk["film.mkv"]);
        _disk.Touch("film.srt", "film.en.srt");
        ComesBack(film);
        Assert.True(File.Exists(_disk["film.srt"]) && File.Exists(_disk["film.en.srt"]));
    }

    /// <summary>The whole way of "Move to Trash", with a file that is held open as the engine does until it is told to
    /// close.</summary>
    [ThrowawayWindowsFact]
    public async Task AFileThatPlays_IsClosed_GoesToTheBin_AndLeavesHistory()
    {
        string film = Film(_disk["film.mkv"]), before = Sum(film);
        _disk.Touch("film.srt");
        var history = new HistoryService(_disk["history.json"]);
        history.Record(film, 60, 600);
        Assert.NotNull(history.Get(film));
        FileStream engine = new(film, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
        var trash = new HistoryTrash(Bin, history.Remove, path =>
        {
            Task.Delay(600).ContinueWith(_ => engine.Dispose()); // the engine takes a moment
            return () => false;
        });

        TrashOutcome outcome = await trash.MoveAsync(film, () => Task.FromResult(true));

        output.WriteLine($"{outcome}; {string.Join("; ", _failures)}");
        Assert.Equal(new TrashOutcome(TrashEnd.Moved, Closed: true, Forgotten: true), outcome);
        Assert.False(File.Exists(film));
        Assert.Null(new HistoryService(_disk["history.json"]).Get(film));
        Assert.True(File.Exists(_disk["film.srt"]));
        Restore(film);
        Assert.Equal(before, Sum(film));
    }

    private static string Drive => Environment.GetEnvironmentVariable("OKP_TRASH_DRIVE")
        ?? throw new InvalidOperationException("OKP_TRASH_DRIVE names no drive.");

    private static string Film(string path, int megabytes = 1)
    {
        File.WriteAllBytes(path, RandomNumberGenerator.GetBytes(megabytes * 1024 * 1024));
        return path;
    }

    private static string Sum(string path) => Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)));

    private void Refused(string path, TrashProblem why)
    {
        TrashFacts facts = Bin.Look(path);
        output.WriteLine($"Look: {facts}");
        Assert.Equal(why, HistoryTrash.ProblemOf(facts));
        Assert.True(File.Exists(path));
    }

    private RecycleResult Recycle(string path, FileIdentity? asked = null)
    {
        RecycleResult result = Bin.Recycle(path, asked);
        output.WriteLine($"Recycle: {result}; {string.Join("; ", _failures.Select(e => $"0x{e.HResult:X8} {e.Message}"))}");
        return result;
    }

    private void StaysWhenTheCallerDidNotLook(string path)
    {
        string before = Sum(path);
        RecycleResult result = Recycle(path);
        Assert.True(File.Exists(path), $"THE FILE IS GONE. The answer was {result}.");
        Assert.Equal(before, Sum(path));
        Assert.Equal(RecycleResult.NotMoved, result);
    }

    private void ComesBack(string path)
    {
        string before = Sum(path);
        Assert.Null(HistoryTrash.ProblemOf(Bin.Look(path)));
        Assert.Equal(RecycleResult.InBin, Recycle(path));
        Assert.False(File.Exists(path));
        Restore(path);
        Assert.Equal(before, Sum(path));
    }

    /// <summary>"Restore" of the Recycle Bin, as the viewer would choose it.</summary>
    private static void Restore(string path)
    {
        Exception? failure = null;
        var thread = new Thread(() =>
        {
            try
            {
                dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("Shell.Application")!)!;
                foreach (dynamic item in shell.NameSpace(10).Items())
                {
                    string from = item.ExtendedProperty("System.Recycle.DeletedFrom");
                    if (!string.Equals(Path.Combine(from, Path.GetFileName(path)), path, StringComparison.OrdinalIgnoreCase))
                        continue;
                    item.InvokeVerb("undelete");
                    for (int i = 0; i < 50 && !File.Exists(path); i++)
                        Thread.Sleep(100);
                    return;
                }
                throw new FileNotFoundException("The Recycle Bin does not list it.", path);
            }
            catch (Exception ex) { failure = ex; }
        });
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        thread.Join();
        Assert.True(failure is null, $"{failure}");
        Assert.True(File.Exists(path), "It did not come back.");
    }

    /// <summary>A setting of the bin of the drive that a file is on.</summary>
    private void Set(string path, string name, object value)
    {
        var volume = new char[64];
        Assert.True(GetVolumeNameForVolumeMountPointW(Path.GetPathRoot(path)!, volume, (uint)volume.Length));
        string text = new string(volume).TrimEnd('\0');
        SetValue(Volumes + text[text.IndexOf('{')..].TrimEnd('\\'), name, value);
    }

    private void SetValue(string key, string name, object value)
    {
        using RegistryKey opened = Registry.CurrentUser.CreateSubKey(key);
        object? before = opened.GetValue(name);
        opened.SetValue(name, value);
        output.WriteLine($@"HKCU\{key} {name}: {before ?? "none"} -> {value}");
        _undo.Add(() =>
        {
            using RegistryKey again = Registry.CurrentUser.CreateSubKey(key);
            if (before is null) again.DeleteValue(name, throwOnMissingValue: false);
            else again.SetValue(name, before);
        });
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetVolumeNameForVolumeMountPointW(string mountPoint, [Out] char[] name, uint size);
}
