using OkPlayer.Core;

namespace OkPlayer.Tests;

public sealed class HandlersTests
{
    [Fact]
    public void One_that_fails_does_not_keep_the_others_from_their_work()
    {
        List<string> did = [];
        Action? handlers = null;
        handlers += () => throw new InvalidOperationException("first");
        handlers += () => did.Add("second");
        handlers += () => throw new IOException("third");
        handlers += () => did.Add("fourth");
        List<string> failed = [];
        Handlers.CallEach(handlers, e => failed.Add(e.Message));
        Assert.Equal(["second", "fourth"], did);
        Assert.Equal(["first", "third"], failed);
    }

    [Fact]
    public void Without_a_handler_nothing_happens() => Handlers.CallEach(null, _ => Assert.Fail());
}
