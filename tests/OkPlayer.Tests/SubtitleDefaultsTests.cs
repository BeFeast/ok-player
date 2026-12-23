using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Which subtitle settings are written to the engine again after a save.</summary>
public sealed class SubtitleDefaultsTests : IDisposable
{
    private readonly string _path = Path.Combine(Path.GetTempPath(), $"okplayer-subtitles-{Guid.NewGuid():N}.json");
    private readonly SettingsService _settings;
    private readonly List<SubtitleChanges> _written = [];

    public SubtitleDefaultsTests()
    {
        _settings = new SettingsService(_path);
        var defaults = new SubtitleDefaults(_settings.Current);
        _settings.Changed += () => _written.Add(defaults.Update(_settings.Current));
    }

    public void Dispose() => File.Delete(_path);

    [Fact]
    public void SwitchingTheHistoryLayout_LeavesTheSubtitlesOfTheFilmAlone()
    {
        HistoryLayouts.Choose(_settings, HistoryLayout.Grid);
        HistoryLayouts.Choose(_settings, HistoryLayout.List);
        Assert.Equal([SubtitleChanges.None, SubtitleChanges.None], _written);
    }

    [Fact]
    public void EachSetting_IsWrittenOnce_AndAlone()
    {
        _settings.Current.SubtitleScale = 1.5;
        _settings.Save();
        _settings.Current.SubtitleStyle = "Bold";
        _settings.Save();
        _settings.Current.SubtitlePosition = 90;
        _settings.Save();
        _settings.Save();
        Assert.Equal([SubtitleChanges.Size, SubtitleChanges.Style, SubtitleChanges.Position, SubtitleChanges.None], _written);
    }

    [Fact]
    public void SettingsChangedTogether_AreAllWritten()
    {
        (_settings.Current.SubtitleScale, _settings.Current.SubtitleStyle, _settings.Current.SubtitlePosition) = (0.8, "Classic", 90);
        _settings.Save();
        Assert.Equal([SubtitleChanges.All], _written);
    }
}
