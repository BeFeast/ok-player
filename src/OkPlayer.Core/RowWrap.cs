using System;
using System.Collections.Generic;

namespace OkPlayer.Core;

/// <summary>Places items side by side, and goes on in a new row where the next one would stick out.</summary>
public static class RowWrap
{
    /// <param name="sizes">Width and height of each item.</param>
    /// <param name="width">The room there is.</param>
    /// <param name="gap">Between items, and between rows.</param>
    /// <returns>The corner of each item, and the room all of them take.</returns>
    public static (IReadOnlyList<(double X, double Y)> Places, double Width, double Height) Place(
        IReadOnlyList<(double Width, double Height)> sizes, double width, double gap)
    {
        var places = new List<(double, double)>(sizes.Count);
        double x = 0, y = 0, row = 0, widest = 0;
        foreach (var (itemWidth, itemHeight) in sizes)
        {
            if (x > 0 && x + itemWidth > width + 0.5) // the layout rounds to whole pixels
            {
                (x, y) = (0, y + row + gap);
                row = 0;
            }
            places.Add((x, y));
            widest = Math.Max(widest, x + itemWidth);
            row = Math.Max(row, itemHeight);
            x += itemWidth + gap;
        }
        return (places, widest, y + row);
    }
}
