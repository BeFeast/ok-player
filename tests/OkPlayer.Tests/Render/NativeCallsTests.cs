using OkPlayer.Mpv;

namespace OkPlayer.Tests.Render;

/// <summary>Calls into the engine run beside each other, and it is not destroyed under any of them.</summary>
public sealed class NativeCallsTests
{
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(10), Blink = TimeSpan.FromMilliseconds(100);

    private readonly NativeCalls _calls = new();

    /// <summary>As a property read, which waits for the player core on a thread of its own.</summary>
    private Thread Read(ManualResetEventSlim answer)
    {
        using var inside = new ManualResetEventSlim();
        var thread = new Thread(() =>
        {
            Assert.True(_calls.TryEnter());
            inside.Set();
            answer.Wait(Soon);
            _calls.Exit();
        }) { IsBackground = true };
        thread.Start();
        Assert.True(inside.Wait(Soon));
        return thread;
    }

    [Fact]
    public async Task A_command_does_not_wait_for_a_read()
    {
        using var answer = new ManualResetEventSlim();
        Thread read = Read(answer);
        var command = Task.Run(() =>
        {
            bool entered = _calls.TryEnter();
            _calls.Exit();
            return entered;
        });
        Assert.True(await command.WaitAsync(Soon / 2)); // the read ends only later
        Assert.True(read.IsAlive);
        answer.Set();
        Assert.True(read.Join(Soon));
    }

    [Fact]
    public async Task Closing_waits_for_every_call_that_has_begun_and_lets_no_other_begin()
    {
        using var first = new ManualResetEventSlim();
        using var second = new ManualResetEventSlim();
        Read(first);
        Read(second);
        var close = Task.Run(() => _calls.Close(Soon));
        Assert.True(SpinWait.SpinUntil(() =>
        {
            if (!_calls.TryEnter())
                return true;
            _calls.Exit();
            return false;
        }, Soon)); // it has begun
        first.Set();
        await Assert.ThrowsAsync<TimeoutException>(() => close.WaitAsync(Blink));
        second.Set();
        Assert.True(await close.WaitAsync(Soon));
        Assert.False(_calls.TryEnter());
    }

    [Fact]
    public void A_call_that_does_not_end_is_not_waited_for_without_limit()
    {
        using var answer = new ManualResetEventSlim();
        Thread read = Read(answer);
        Assert.False(_calls.Close(Blink)); // the engine is left alone then
        Assert.False(_calls.TryEnter());
        answer.Set();
        Assert.True(read.Join(Soon));
        Assert.True(_calls.Close(Blink));
    }
}
