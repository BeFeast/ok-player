using OkPlayer.Core;

namespace OkPlayer.Tests;

public class LaunchTargetTests
{
    private const string Program = @"C:\Program Files\OK Player\OkPlayer.exe";
    private static readonly string Film = Path.GetFullPath("film.mkv");

    private static bool Exists(string path) => path == Film;

    [Fact]
    public void A_second_launch_brings_its_place_and_tracks()
    {
        foreach (string first in new[] { Program, "OkPlayer.exe", "okplayer", @"..\OkPlayer.exe" })
            Assert.Equal(new LaunchTarget(Film, 1342, 2, 1, Named: true), LaunchTarget.OfCommandLine(
                [first, "film.mkv", "--resume", "1342", "--sub", "2", "--audio", "1"], Program, Exists));
        Assert.Equal(new LaunchTarget(Film, 0, -1, null, Named: true), LaunchTarget.OfCommandLine(
            ["film.mkv", "--resume", "0", "--sub", "no"], Program, Exists)); // without the program
    }

    [Fact]
    public void The_player_itself_is_never_what_to_open() =>
        Assert.Equal(new LaunchTarget(null), LaunchTarget.OfCommandLine(["OkPlayer.exe"], Program, _ => true));

    [Fact]
    public void A_relative_name_becomes_the_full_path()
    {
        Assert.Equal(Film, LaunchTarget.Of(["film.mkv"], Exists).File);
        Assert.Equal(Film, LaunchTarget.Of([Path.Combine("films", "..", "film.mkv")], Exists).File);
    }

    [Fact]
    public void A_file_that_is_not_there_is_named_and_not_opened()
    {
        Assert.Equal(new LaunchTarget(null, Named: true), LaunchTarget.Of(["gone.mkv", "--resume", "5"], Exists));
        Assert.Equal(Film, LaunchTarget.Of(["gone.mkv", "film.mkv"], Exists).File);
        Assert.False(LaunchTarget.Of(["--resume", "5"], Exists).Named);
    }

    [Fact]
    public void An_address_is_taken_as_it_is_and_not_looked_for() =>
        Assert.Equal("https://example.test/a/../film", LaunchTarget.Of(
            ["https://example.test/a/../film"], _ => throw new InvalidOperationException()).File);

    [Fact]
    public void Only_relative_names_of_files_are_spelled_out_for_the_running_player()
    {
        Assert.Equal([Film, "--resume=5", "--sub", "2"],
            LaunchTarget.WithFullPaths(["film.mkv", "--resume=5", "--sub", "2"], Exists));
        Assert.Null(LaunchTarget.WithFullPaths(["gone.mkv", "https://example.test/film", "--sub", "2"], Exists));
        Assert.Null(LaunchTarget.WithFullPaths([], Exists));
        if (OperatingSystem.IsWindows()) // elsewhere a full path looks like a switch
            Assert.Null(LaunchTarget.WithFullPaths([Film], Exists)); // so the process that is started does not start another
    }

    [Fact]
    public void A_launch_during_the_start_waits_for_the_window_with_its_place_and_tracks()
    {
        var handoff = new LaunchHandoff();
        var opened = new List<LaunchTarget>();
        var launch = new LaunchTarget(Film, 1342, 2, 1, Named: true);

        handoff.Arrived(new LaunchTarget("earlier.mkv", 5));
        handoff.Arrived(launch);
        handoff.Arrived(new LaunchTarget(null)); // only asks for the window
        Assert.Empty(opened);
        handoff.Ready(opened.Add);
        Assert.Equal([launch], opened);

        handoff.Arrived(launch with { Resume = 0 });
        handoff.Arrived(new LaunchTarget(null));
        Assert.Equal([launch, launch with { Resume = 0 }, new LaunchTarget(null)], opened);
    }
}
