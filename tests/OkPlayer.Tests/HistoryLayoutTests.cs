using System.Text.Json.Nodes;
using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The remembered History layout, and settings files from before there was one.</summary>
public sealed class HistoryLayoutTests : IDisposable
{
    private readonly string _path = Path.Combine(Path.GetTempPath(), $"okplayer-layout-{Guid.NewGuid():N}.json");

    public void Dispose() => File.Delete(_path);

    private HistoryLayout Stored => HistoryLayouts.Of(new SettingsService(_path).Current);
    private JsonNode? StoredKey => JsonNode.Parse(File.ReadAllText(_path))!["appearance"]!["history_layout"];

    [Fact]
    public void Choice_SurvivesARestart_BothWays()
    {
        Assert.Equal(HistoryLayout.List, Stored); // no file yet
        Assert.True(HistoryLayouts.Choose(new SettingsService(_path), HistoryLayout.Grid));
        Assert.Equal(HistoryLayout.Grid, Stored);
        Assert.Equal("Grid", (string?)StoredKey);
        Assert.True(HistoryLayouts.Choose(new SettingsService(_path), HistoryLayout.List));
        Assert.Equal(HistoryLayout.List, Stored);
    }

    [Fact]
    public void ChoosingTheShownLayout_WritesNothing()
    {
        Assert.False(HistoryLayouts.Choose(new SettingsService(_path), HistoryLayout.List));
        Assert.False(File.Exists(_path));
    }

    [Fact]
    public void FileWithoutTheKey_ShowsRows_AndIsNotGivenOne()
    {
        File.WriteAllText(_path, """{"version":2,"appearance":{"theme":"Dark","palette":"Scope"},"future":{"x":1}}""");
        Assert.Equal(HistoryLayout.List, Stored);
        new SettingsService(_path).Save();
        Assert.Null(StoredKey);
    }

    [Fact]
    public void Choice_KeepsTheOtherSettings()
    {
        File.WriteAllText(_path, """{"version":2,"appearance":{"theme":"Dark","palette":"Scope"},"future":{"x":1}}""");
        HistoryLayouts.Choose(new SettingsService(_path), HistoryLayout.Grid);
        var settings = new SettingsService(_path).Current;
        Assert.Equal(("Dark", "Scope", "Grid"), (settings.Theme, settings.Palette, settings.HistoryLayout));
        Assert.Equal(1, (int?)JsonNode.Parse(File.ReadAllText(_path))!["future"]!["x"]);
    }

    [Fact]
    public void FlatFileOfOldVersions_ShowsRows_AndTakesAChoice()
    {
        File.WriteAllText(_path, """{"SchemaVersion":1,"Theme":"Light"}""");
        Assert.Equal(HistoryLayout.List, Stored);
        HistoryLayouts.Choose(new SettingsService(_path), HistoryLayout.Grid);
        Assert.Equal(HistoryLayout.Grid, Stored);
        Assert.Equal("Light", new SettingsService(_path).Current.Theme);
    }

    [Theory]
    [InlineData("\"Timeline\"")] // of a newer version
    [InlineData("7")]
    public void UnknownValue_ShowsRows(string value)
    {
        File.WriteAllText(_path, "{\"version\":2,\"appearance\":{\"history_layout\":" + value + "}}");
        Assert.Equal(HistoryLayout.List, Stored);
    }

    [Fact]
    public void ValueOfANewerVersion_IsKeptOnSave()
    {
        File.WriteAllText(_path, """{"version":2,"appearance":{"history_layout":"Timeline"}}""");
        new SettingsService(_path).Save();
        Assert.Equal("Timeline", (string?)StoredKey);
    }
}
