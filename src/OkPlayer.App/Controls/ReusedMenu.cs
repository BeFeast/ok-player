using System;
using System.Collections.Generic;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using OkPlayer.Core;
using Windows.Foundation;

namespace OkPlayer.App.Controls;

/// <summary>The one context menu of a place, filled anew each time it opens. A menu made for every opening is let go of
/// when the garbage collector finds it. If a screen reader has read it, Windows App SDK (up to 2.7.2) then waits for
/// messages in the middle of a frame, and ends the process because one came (#1609).</summary>
/// <param name="styled">In the look of the player's own menus.</param>
internal sealed class ReusedMenu(bool styled = false)
{
    private readonly MenuTurns _turns = new();
    private MenuFlyout? _menu;
    private DispatcherQueueTimer? _lost;

    /// <param name="at">In <paramref name="target"/>, or null for a place next to it.</param>
    /// <param name="closed">Runs once, when this menu is gone and the focus is back.</param>
    public void Show(IReadOnlyList<MenuFlyoutItemBase> items, FrameworkElement target, Point? at, Action? closed = null)
    {
        MenuFlyout menu = _menu ??= Make();
        if (!_turns.Begin(() => Show(items, target, at, closed), closed))
        {
            menu.Hide();
            _lost!.Start();
            return;
        }
        menu.Items.Clear();
        foreach (MenuFlyoutItemBase item in items)
            menu.Items.Add(item);
        var options = new FlyoutShowOptions { ShowMode = FlyoutShowMode.Standard };
        if (at is { } point)
            options.Position = point;
        menu.ShowAt(target, options);
        if (menu.IsOpen)
            _turns.Shown();
    }

    private MenuFlyout Make()
    {
        var menu = new MenuFlyout();
        if (styled && Application.Current.Resources.TryGetValue("OkMenuFlyoutPresenterStyle", out var found) && found is Style style)
            menu.MenuFlyoutPresenterStyle = style;
        menu.Opened += (_, _) => _turns.Shown();
        menu.Closed += (_, _) => _turns.Closed(menu.Items.Clear);
        // One that is hidden before it was drawn may never say that it closed, and must not keep the next one away.
        _lost = menu.DispatcherQueue.CreateTimer();
        _lost.Interval = TimeSpan.FromSeconds(1);
        _lost.IsRepeating = false;
        _lost.Tick += (_, _) =>
        {
            if (_turns.Waiting && !menu.IsOpen)
                _turns.Closed(menu.Items.Clear);
        };
        return menu;
    }
}
