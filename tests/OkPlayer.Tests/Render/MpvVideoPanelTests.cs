using Microsoft.UI.Xaml.Media;
using OkPlayer.Render;

namespace OkPlayer.Tests.Render;

public sealed class MpvVideoPanelTests : IDisposable
{
    private readonly MpvVideoPanel _panel = new();
    private int _ready;
    private int _failed;

    public MpvVideoPanelTests()
    {
        _panel.EngineReady += (_, _) => _ready++;
        _panel.EngineInitFailed += (_, _) => _failed++;
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void CloseAndUnloadReleaseOnceInDependencyOrder(bool closeFirst)
    {
        _panel.RaiseLoaded();
        Assert.Equal(1, _ready);
        Assert.NotNull(_panel.Engine);
        if (closeFirst) _panel.Dispose();
        else _panel.RaiseUnloaded();

        Assert.Null(_panel.Engine);
        Assert.Equal(["start", "stop", "render", "swap", "mpv", "device"], CompositionTarget.Trace);
        if (closeFirst) _panel.RaiseUnloaded();
        else _panel.Dispose();
        _panel.Dispose();
        Assert.Equal(6, CompositionTarget.Trace.Count);
    }

    [Fact]
    public void ClosedBeforeLoadIgnoresLateLoadAndOpen()
    {
        _panel.Dispose();
        _panel.RaiseLoaded();
        _panel.Open("late.mp4");

        Assert.Null(_panel.Engine);
        Assert.Equal(0, _ready);
        Assert.Equal(0, _failed);
        Assert.Empty(CompositionTarget.Trace);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void CloseInsideDeviceConstructorRollsBackAndDoesNotReportFailure(bool throws)
    {
        GlInteropDevice.OnCreate = () =>
        {
            _panel.Dispose();
            if (throws) throw new NotSupportedException();
        };
        _panel.RaiseLoaded();
        Assert.Null(_panel.Engine);
        Assert.Null(_panel.EngineInitFailure);
        Assert.Equal(0, _ready);
        Assert.Equal(0, _failed);
        if (throws) Assert.Empty(CompositionTarget.Trace);
        else Assert.Equal(["device"], CompositionTarget.Trace);
    }

    [Fact]
    public void InitFailureStillReportsAndCanRetryUntilClosed()
    {
        GlInteropDevice.OnCreate = () => throw new NotSupportedException();
        _panel.RaiseLoaded();
        Assert.Equal(1, _failed);
        Assert.IsType<NotSupportedException>(_panel.EngineInitFailure);
        GlInteropDevice.OnCreate = null;
        _panel.RaiseLoaded();
        Assert.Equal(1, _ready);
        Assert.Null(_panel.EngineInitFailure);
        _panel.Dispose();
        _panel.RaiseLoaded();
        Assert.Equal(1, _ready);
        Assert.Null(_panel.Engine);
    }

    public void Dispose()
    {
        GlInteropDevice.OnCreate = null;
        _panel.Dispose();
        CompositionTarget.Trace.Clear();
    }
}
