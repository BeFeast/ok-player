using OkPlayer.Mpv;
using OkPlayer.Render;

namespace OkPlayer.Tests.Render;

/// <summary>Tests that point the process to another folder of the user. They run alone.</summary>
[CollectionDefinition(Name, DisableParallelization = true)]
public sealed class UserFolder
{
    public const string Name = "user folder";
}

/// <summary>Windows shows the title of the engine in its volume mixer, where a film is not named, in a private session or
/// not (#1633).</summary>
[Collection(UserFolder.Name)]
public sealed class MixerNameTests : IDisposable
{
    private const string Variable = "XDG_CONFIG_HOME"; // where .NET finds ApplicationData on Linux

    private readonly string _folder = Directory.CreateTempSubdirectory("okplayer-title-").FullName;
    private readonly string? _before = Environment.GetEnvironmentVariable(Variable);

    public void Dispose()
    {
        Environment.SetEnvironmentVariable(Variable, _before);
        Directory.Delete(_folder, recursive: true);
        Microsoft.UI.Xaml.Media.CompositionTarget.Trace.Clear();
    }

    private static Dictionary<string, string> OptionsOfTheEngine()
    {
        using var panel = new MpvVideoPanel();
        panel.RaiseLoaded();
        return MpvContext.Options;
    }

    [Fact]
    public void The_engine_is_called_after_the_player() => Assert.Equal("OK Player", OptionsOfTheEngine()["title"]);

    /// <summary>On Windows the folder cannot be moved, and the mpv.conf there belongs to whoever runs the tests.</summary>
    [Fact]
    public void The_mpv_conf_of_the_viewer_does_not_bring_the_film_back()
    {
        if (OperatingSystem.IsWindows())
            return;
        Environment.SetEnvironmentVariable(Variable, _folder);
        Assert.StartsWith(_folder, MpvVideoPanel.UserConfigPath);
        Directory.CreateDirectory(Path.GetDirectoryName(MpvVideoPanel.UserConfigPath)!);
        File.WriteAllLines(MpvVideoPanel.UserConfigPath, ["title=${media-title}", "volume-max=150"]);
        var options = OptionsOfTheEngine();
        Assert.Equal("150", options["volume-max"]); // it was read
        Assert.Equal("OK Player", options["title"]);
    }
}
