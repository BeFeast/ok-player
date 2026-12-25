using System.Diagnostics;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The window does not wait for ever when the player closes, and nothing of the viewer's is lost for it.</summary>
public sealed class ClosingTests : IDisposable
{
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(10), Limit = TimeSpan.FromMilliseconds(200);

    private readonly ManualResetEventSlim _never = new(); // until the test is over
    private readonly List<string> _log = [];

    public void Dispose() => _never.Set();

    private void Log(string line)
    {
        lock (_log)
            _log.Add(line);
    }

    /// <summary>On a thread of its own, so that a wait without a limit fails the test and does not hang it.</summary>
    private static async Task<TimeSpan> TimeAsync(Action close)
    {
        var clock = Stopwatch.StartNew();
        await Task.Factory.StartNew(close, TaskCreationOptions.LongRunning).WaitAsync(Soon);
        return clock.Elapsed;
    }

    [Fact]
    public async Task An_engine_that_does_not_end_is_left_alone_and_named()
    {
        bool done = false, all = true;
        TimeSpan took = await TimeAsync(() => all = ClosingWork.Finish(Limit, Log,
            ("previews", () => _never.Wait()), ("pictures", () => done = true)));
        Assert.True(took >= Limit * 0.9, $"{took}");
        Assert.True(done);
        Assert.False(all);
        Assert.Equal(["close: previews did not end within 0.2 s, and is left alone"], _log);
    }

    [Fact]
    public async Task Nobody_waits_for_the_limit_when_everything_ends()
    {
        bool all = false;
        TimeSpan took = await TimeAsync(() => all = ClosingWork.Finish(Soon * 3, Log, ("previews", () => { }), ("pictures", () => { })));
        Assert.True(all);
        Assert.True(took < Soon / 2, $"{took}");
        Assert.Empty(_log);
    }

    [Fact]
    public void What_fails_is_named_and_does_not_stop_the_close()
    {
        Assert.False(ClosingWork.Finish(Soon, Log, ("previews", () => throw new IOException("C:\\private.mkv")), ("pictures", () => { })));
        Assert.Equal(["close: previews failed (IOException)"], _log); // and no path in the log
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)] // the process ends all the same
    public void When_the_engine_is_stuck_the_rest_is_saved_and_then_the_process_ends(bool fails)
    {
        var steps = new List<string>();
        using var ended = new ManualResetEventSlim();
        using var stuck = new ManualResetEventSlim();
        bool wentOn = false;
        var window = new Thread(() =>
        {
            using (new CloseGuard("the engine", Limit, Log,
                save: () =>
                {
                    steps.Add("save");
                    if (fails)
                        throw new IOException();
                },
                end: () =>
                {
                    steps.Add("end");
                    ended.Set();
                }))
            {
                stuck.Wait();
            }
            wentOn = true;
        }) { IsBackground = true };
        window.Start();
        Assert.True(ended.Wait(Soon));
        Assert.Equal(["save", "end"], steps);
        Assert.Equal("close: the engine did not end within 0.2 s; saving the rest and ending the process", _log[0]);
        Assert.Equal(fails ? 2 : 1, _log.Count);

        // It ends after all, while the process is going away: the window must not save everything a second time.
        stuck.Set();
        Assert.False(window.Join(Limit));
        Assert.False(wentOn);
    }

    [Fact]
    public void An_engine_that_ends_during_the_save_does_not_let_the_window_go_on()
    {
        using var saving = new ManualResetEventSlim();
        using var saved = new ManualResetEventSlim();
        using var ended = new ManualResetEventSlim();
        using var stuck = new ManualResetEventSlim();
        bool wentOn = false;
        var window = new Thread(() =>
        {
            using (new CloseGuard("the engine", Limit, Log,
                save: () =>
                {
                    saving.Set();
                    saved.Wait();
                },
                end: ended.Set))
            {
                stuck.Wait();
            }
            wentOn = true;
        }) { IsBackground = true };
        window.Start();
        Assert.True(saving.Wait(Soon));
        stuck.Set();
        Assert.False(window.Join(Limit)); // or both would save, and the process could exit under the save
        Assert.False(ended.IsSet);
        saved.Set();
        Assert.True(ended.Wait(Soon));
        Assert.False(window.Join(Limit));
        Assert.False(wentOn);
    }

    /// <summary>How the process ends after this work, with so many engines still there.</summary>
    private string EndAfter(int engines, params (string, Action)[] work)
    {
        string how = "";
        var end = new ProcessEnd(() => engines, () => how += "exit", () => how += "kill");
        end.Finish(Limit, Log, work);
        end.Now();
        return how;
    }

    [Fact]
    public void The_process_exits_as_usual_when_everything_has_ended() =>
        Assert.Equal("exit", EndAfter(0, ("previews", () => { }), ("pictures", () => { })));

    [Fact]
    public void An_exit_does_not_wait_for_what_was_left_alone() =>
        Assert.Equal("kill", EndAfter(0, ("previews", () => _never.Wait()), ("pictures", () => { })));

    /// <summary>The engine gives up on itself without an error, and so do the pictures of History.</summary>
    [Fact]
    public void An_exit_does_not_wait_for_an_engine_nobody_spoke_of() =>
        Assert.Equal("kill", EndAfter(1, ("previews", () => { }), ("pictures", () => { })));

    [Fact]
    public async Task An_engine_that_ends_in_time_ends_no_process()
    {
        bool saved = false, ended = false;
        TimeSpan took = await TimeAsync(() =>
        {
            using (new CloseGuard("the engine", Limit, Log, () => saved = true, () => ended = true)) { }
        });
        Assert.True(took < Limit, $"{took}");
        await Task.Delay(Limit * 2);
        Assert.False(saved || ended);
        Assert.Empty(_log);
    }
}
