using Microsoft.UI.Xaml.Media;
using OkPlayer.Mpv;
using OkPlayer.Render;

namespace OkPlayer.Tests.Render;

[Collection("engine probe")] // it is static in part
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

    /// <summary>Music, or a video behind Home: the panel has had no size yet, so there is no swap chain.</summary>
    private MpvRenderContext LoadOutOfSight()
    {
        _panel.Resize(0, 0);
        _panel.RaiseLoaded();
        Assert.Equal(1, _ready);
        return MpvRenderContext.Last!;
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void The_engine_gets_its_answer_without_a_picture_and_without_a_tick(bool shown)
    {
        var engine = LoadOutOfSight();
        if (shown)
            _panel.Resize(100, 100);
        var thread = new Thread(() =>
        {
            engine.Asks(frame: false); // the decoder wants memory
            engine.Asks(frame: false);
        });
        thread.Start();
        thread.Join();
        Assert.Empty(engine.Calls); // never on the thread that asks
        Assert.Equal(1, _panel.DispatcherQueue.Waiting); // one answer does for both
        engine.During = () => engine.Asks(frame: false);
        _panel.DispatcherQueue.RunNext();
        Assert.Equal(1, _panel.DispatcherQueue.Waiting); // what it asks meanwhile is answered too
        _panel.DispatcherQueue.RunNext();
        Assert.Equal(["update", "update"], engine.Calls);
        Assert.Equal(0, _panel.DispatcherQueue.Waiting);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the answer comes with a composition tick
    public void A_frame_that_cannot_be_drawn_is_taken_and_the_last_one_is_drawn_when_the_video_is_shown(bool queued)
    {
        var engine = LoadOutOfSight();
        engine.Asks(frame: true);
        if (queued)
            _panel.DispatcherQueue.RunNext();
        else
            CompositionTarget.Tick();
        Assert.Equal(["update", "skip", "swap"], engine.Calls);
        CompositionTarget.Tick();
        Assert.Equal("update", engine.Calls[^1]);

        engine.Calls.Clear();
        _panel.Resize(100, 100);
        CompositionTarget.Tick();
        Assert.Equal(["update", "render", "swap"], engine.Calls);
    }

    [Theory]
    [InlineData("invalid parameter", 1)] // and not once for every frame
    [InlineData(null, 0)]
    public void An_engine_that_does_not_skip_a_frame_is_logged_once(string? error, int lines)
    {
        var log = new List<string>();
        MpvVideoPanel.MpvLogMessage = (level, prefix, text) => log.Add($"{level} {prefix} {text}");
        var engine = LoadOutOfSight();
        engine.SkipError = error;
        for (int frame = 0; frame < 3; frame++)
        {
            engine.Asks(frame: true);
            _panel.DispatcherQueue.RunNext();
        }
        Assert.Equal(3, engine.Calls.Count(call => call == "skip"));
        Assert.Equal(lines, log.Count);
        Assert.All(log, line => Assert.EndsWith(error!, line));
    }

    [Fact]
    public void A_frame_that_can_be_drawn_waits_for_its_tick()
    {
        _panel.RaiseLoaded();
        var engine = MpvRenderContext.Last!;
        CompositionTarget.Tick(); // the first one always draws
        engine.Calls.Clear();
        engine.Asks(frame: true);
        _panel.DispatcherQueue.RunNext();
        Assert.Equal(["update"], engine.Calls);
        CompositionTarget.Tick();
        Assert.Equal(["update", "update", "render", "swap"], engine.Calls);
    }

    [Fact]
    public void An_answer_that_comes_after_the_close_does_nothing()
    {
        var engine = LoadOutOfSight();
        engine.Asks(frame: true);
        _panel.Dispose();
        _panel.DispatcherQueue.RunNext();
        CompositionTarget.Tick();
        Assert.Empty(engine.Calls);
    }

    public void Dispose()
    {
        GlInteropDevice.OnCreate = null;
        MpvVideoPanel.MpvLogMessage = null;
        _panel.Dispose();
        CompositionTarget.Trace.Clear();
    }
}
