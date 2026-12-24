namespace OkPlayer.Core;

/// <summary>Items of one group, laid out in lines of the same height.</summary>
/// <param name="Count">How many there are.</param>
/// <param name="Columns">How many share a line.</param>
/// <param name="Top">Where the first line begins, from the top of the visible part.</param>
/// <param name="Height">The height of all lines.</param>
public readonly record struct PosterBlock(int Count, int Columns, double Top, double Height);

/// <summary>Which entries of a long page get their pictures now: those on screen, then the nearest ones.</summary>
public static class PosterWindow
{
    /// <summary>The indexes of the items, counted through all blocks: those on screen from top to bottom, then those up to
    /// half a screen away, the nearest first. The work does not grow with the length of the page.</summary>
    /// <param name="height">The height of the visible part.</param>
    public static IReadOnlyList<int> Pick(IEnumerable<PosterBlock> blocks, double height)
    {
        var found = new List<(double Distance, int Index)>();
        if (!(height > 0) || !double.IsFinite(height))
            return [];
        double near = height / 2;
        int start = 0;
        foreach (var block in blocks)
        {
            if (block.Count > 0 && block.Height > 0 && double.IsFinite(block.Top) && double.IsFinite(block.Height))
            {
                int columns = Math.Max(1, block.Columns);
                int lines = (block.Count + columns - 1) / columns;
                double line = block.Height / lines;
                int first = (int)Math.Clamp(Math.Floor((-near - block.Top) / line), 0, lines);
                int end = (int)Math.Clamp(Math.Ceiling((height + near - block.Top) / line), 0, lines);
                for (int i = first; i < end; i++)
                {
                    double top = block.Top + i * line, bottom = top + line;
                    double distance = bottom <= 0 ? -bottom + 1 : top >= height ? top - height + 1 : 0;
                    for (int index = i * columns; index < Math.Min(block.Count, (i + 1) * columns); index++)
                        found.Add((distance, start + index));
                }
            }
            start += block.Count;
        }
        return found.OrderBy(item => item.Distance).Select(item => item.Index).ToList(); // stable: page order stays
    }

    /// <summary>How many items of at least <paramref name="item"/> width a line of a uniform grid has.</summary>
    public static int Columns(double width, double item, double spacing) =>
        width > 0 && item > 0 ? Math.Max(1, (int)Math.Floor((width + spacing) / (item + spacing))) : 1;
}
