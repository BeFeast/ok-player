using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The filters of History stay inside a narrow window.</summary>
public sealed class RowWrapTests
{
    private static readonly (double, double)[] Six = { (40, 28), (62, 28), (72, 28), (58, 28), (74, 28), (86, 28) };

    [Fact]
    public void AWideWindow_HasOneRow()
    {
        var (places, width, height) = RowWrap.Place(Six, 668, 6);
        Assert.All(places, place => Assert.Equal(0, place.Y));
        Assert.Equal((422, 28), (width, height));
    }

    [Theory]
    [InlineData(300)]
    [InlineData(150)]
    [InlineData(86)]
    public void ANarrowWindow_GoesOnBelow_AndNothingSticksOutOrOverlaps(double room)
    {
        var (places, width, height) = RowWrap.Place(Six, room, 6);
        Assert.True(width <= room);
        Assert.True(height > 28);
        for (int i = 0; i < Six.Length; i++)
        {
            Assert.True(places[i].X + Six[i].Item1 <= room);
            if (i > 0)
                Assert.True(places[i].Y >= places[i - 1].Y + 28 + 6
                    || (places[i].Y == places[i - 1].Y && places[i].X >= places[i - 1].X + Six[i - 1].Item1 + 6));
        }
    }

    [Fact]
    public void AnItemWiderThanTheRoom_LeavesNoEmptyRowAboveIt() =>
        Assert.Equal((0, 0), RowWrap.Place(new[] { (200.0, 28.0) }, 100, 6).Places[0]);
}
