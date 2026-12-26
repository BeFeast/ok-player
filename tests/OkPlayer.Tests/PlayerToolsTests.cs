using System.Diagnostics;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>By itself: it ends the programs of every other test, and takes every thread that those would need.</summary>
[CollectionDefinition(nameof(PlayerToolsTests), DisableParallelization = true)]
public sealed class PlayerToolsByThemselves;

[Collection(nameof(PlayerToolsTests))]
public sealed class PlayerToolsTests
{
    /// <summary>yt-dlp unpacks itself and starts a second program, so what a program has started has to end too.</summary>
    [Fact]
    public async Task A_program_and_its_child_end_with_the_player_also_when_every_shared_thread_is_taken()
    {
        if (!OperatingSystem.IsWindows())
            return; // there the player has no such job
        string folder = Directory.CreateTempSubdirectory("okplayer-tools-").FullName;
        string told = Path.Combine(folder, "ids.txt");
        string shell = Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe");
        string script = "$c = Start-Process -PassThru -WindowStyle Hidden ping.exe -ArgumentList '-n','300','127.0.0.1'; "
            + $"[IO.File]::WriteAllText('{told}.part', \"$PID $($c.Id)\"); [IO.File]::Move('{told}.part', '{told}'); Start-Sleep 300";
        Task<ToolOutput> run = BoundedProcess.RunAsync(
            shell, ["-NoProfile", "-NonInteractive", "-Command", script], TimeSpan.FromMinutes(5), 1 << 20, folder, default);
        for (var clock = Stopwatch.StartNew(); !File.Exists(told); await Task.Delay(20))
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(60), "The program has not started.");
        Process[] both = [.. File.ReadAllText(told).Split(' ').Select(id => Process.GetProcessById(int.Parse(id)))];
        Assert.Equal(2, both.Length);

        using var free = new ManualResetEventSlim();
        Task[] taken = [.. Enumerable.Range(0, ThreadPool.ThreadCount + 200).Select(_ => Task.Run(() => free.Wait()))];
        try
        {
            PlayerTools.EndAll();

            Assert.All(both, process => Assert.True(process.WaitForExit(5000), "It runs on."));
        }
        finally
        {
            free.Set();
            await Task.WhenAll(taken);
        }
        await run.WaitAsync(TimeSpan.FromSeconds(40)); // it ended by itself, as far as this can tell
        Directory.Delete(folder, recursive: true);
    }

    [Fact]
    public void Ending_them_without_any_is_fine() => PlayerTools.EndAll();
}
