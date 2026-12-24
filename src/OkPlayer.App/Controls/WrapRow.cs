using System;
using System.Collections.Generic;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.Core;
using Windows.Foundation;

namespace OkPlayer.App.Controls;

/// <summary>A row of buttons that goes on in a second row when the window is too narrow or the text too large. The
/// places come from <see cref="RowWrap"/>.</summary>
public sealed partial class WrapRow : Panel
{
    private const double Gap = 6;

    protected override Size MeasureOverride(Size availableSize)
    {
        foreach (UIElement child in Children)
            child.Measure(new Size(availableSize.Width, double.PositiveInfinity));
        var (_, width, height) = Place(availableSize.Width, out _);
        return new Size(Math.Min(width, availableSize.Width), height);
    }

    protected override Size ArrangeOverride(Size finalSize)
    {
        var (places, _, _) = Place(finalSize.Width, out List<UIElement> shown);
        for (int i = 0; i < shown.Count; i++)
            shown[i].Arrange(new Rect(new Point(places[i].X, places[i].Y), shown[i].DesiredSize));
        return finalSize;
    }

    private (IReadOnlyList<(double X, double Y)> Places, double Width, double Height) Place(double width, out List<UIElement> shown)
    {
        shown = Children.Where(child => child.Visibility == Visibility.Visible).ToList();
        return RowWrap.Place(shown.Select(child => (child.DesiredSize.Width, child.DesiredSize.Height)).ToList(), width, Gap);
    }
}
