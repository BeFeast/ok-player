using System;
using System.Collections.Generic;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Windows.Foundation;

namespace OkPlayer.App.Controls;

/// <summary>The one context menu of a place, filled anew each time it opens. A menu made for every opening is let go of
/// when the garbage collector finds it. If a screen reader has read it, Windows App SDK (up to 2.7.2) then waits for
/// messages in the middle of a frame, and ends the process because one came (#1609).</summary>
/// <param name="styled">In the look of the player's own menus.</param>
internal sealed class ReusedMenu(bool styled = false)
{
    private MenuFlyout? _menu;
    private Action? _closed;
    private Action? _next; // asked for while the last one was still closing

    /// <param name="at">In <paramref name="target"/>, or null for a place next to it.</param>
    /// <param name="closed">Runs once, when this menu is gone and the focus is back.</param>
    public void Show(IReadOnlyList<MenuFlyoutItemBase> items, FrameworkElement target, Point? at, Action? closed = null)
    {
        MenuFlyout menu = _menu ??= Make();
        if (menu.IsOpen)
        {
            _next = () => Show(items, target, at, closed);
            menu.Hide();
            return;
        }
        menu.Items.Clear();
        foreach (MenuFlyoutItemBase item in items)
            menu.Items.Add(item);
        _closed = closed;
        var options = new FlyoutShowOptions { ShowMode = FlyoutShowMode.Standard };
        if (at is { } point)
            options.Position = point;
        menu.ShowAt(target, options);
    }

    private MenuFlyout Make()
    {
        var menu = new MenuFlyout();
        if (styled && Application.Current.Resources.TryGetValue("OkMenuFlyoutPresenterStyle", out var found) && found is Style style)
            menu.MenuFlyoutPresenterStyle = style;
        menu.Closed += (_, _) =>
        {
            menu.Items.Clear(); // they hold what they act on
            Action? closed = _closed, next = _next;
            _closed = _next = null;
            closed?.Invoke();
            next?.Invoke();
        };
        return menu;
    }
}
