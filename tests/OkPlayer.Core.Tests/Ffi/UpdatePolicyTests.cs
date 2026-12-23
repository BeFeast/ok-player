using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

public class UpdatePolicyTests
{
    [Fact]
    public void Intervals_are_those_of_the_core()
    {
        Assert.Equal(TimeSpan.FromMinutes(28), UpdatePolicy.CheckInterval);
        Assert.Equal(TimeSpan.FromMinutes(5), UpdatePolicy.AutomaticCheckThrottle);
    }
}
