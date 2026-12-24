using System;
using System.Collections.Generic;
using System.Linq;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OkPlayer.App.ViewModels;
using OkPlayer.Core;
using Windows.Foundation;

namespace OkPlayer.App.Views;

// Pictures for the entries on screen and near it. What is made and when is up to PosterQueue.
public sealed partial class HistoryView
{
    private PosterQueue? _posters;
    private DispatcherQueueTimer? _posterTimer;
    private bool _postersAgain; // the page was filled anew: try again what gave no picture

    /// <summary>Shared with Home. Set once by the host.</summary>
    internal PosterQueue? Posters
    {
        set
        {
            _posters = value;
            _posterTimer = DispatcherQueue.CreateTimer();
            _posterTimer.Interval = TimeSpan.FromMilliseconds(150);
            _posterTimer.IsRepeating = false;
            _posterTimer.Tick += (_, _) => AskForPosters();
            if (value is not null)
                value.Changed += OnPosterChanged;
            Unloaded += (_, _) =>
            {
                _posterTimer.Stop();
                if (value is not null)
                    value.Changed -= OnPosterChanged;
            };
            Scroll.ViewChanged += (_, _) => LookForPosters();
            Scroll.SizeChanged += (_, _) => LookForPosters();
            ListPanel.SizeChanged += (_, _) => LookForPosters();
            RegisterPropertyChangedCallback(VisibilityProperty, (_, _) => LookForPosters());
        }
    }

    /// <summary>Ask for pictures as soon as the page has rested for a moment, not at every step of a scroll or at every
    /// letter of a search.</summary>
    /// <param name="again">Also those that got none before.</param>
    private void LookForPosters(bool again = false)
    {
        _postersAgain |= again;
        _posterTimer?.Stop();
        _posterTimer?.Start();
    }

    private void AskForPosters()
    {
        if (_posters is null)
            return;
        if (Visibility != Visibility.Visible)
        {
            _posters.Want(PosterPage.History, Array.Empty<string>());
            return;
        }
        var rows = _groups.SelectMany(group => group.Rows).ToList();
        var picked = ListPanel.Visibility == Visibility.Visible
            ? PosterWindow.Pick(PosterBlocks(), Scroll.ViewportHeight).Select(index => rows[index].Path).ToList()
            : new List<string>();
        _posters.Want(PosterPage.History, picked, _postersAgain);
        _postersAgain = false;
    }

    /// <summary>Where the rows or cards of every group are.</summary>
    private List<PosterBlock> PosterBlocks()
    {
        ItemsControl list = _layout == HistoryLayout.Grid ? CardGroupsList : GroupsList;
        var blocks = new List<PosterBlock>();
        for (int i = 0; i < _groups.Count; i++)
        {
            FrameworkElement? items = null;
            if (list.ContainerFromIndex(i) is { } container && VisualTreeHelper.GetChildrenCount(container) > 0
                && VisualTreeHelper.GetChild(container, 0) is Panel panel)
                items = panel.Children.OfType<FrameworkElement>().FirstOrDefault(child => child is ItemsControl or ItemsRepeater);
            int count = _groups[i].Rows.Count;
            if (items is null)
            {
                blocks.Add(new PosterBlock(count, 1, 0, 0)); // not laid out yet; the size changes when it is
                continue;
            }
            int columns = items is ItemsRepeater { Layout: UniformGridLayout grid }
                ? PosterWindow.Columns(items.ActualWidth, grid.MinItemWidth, grid.MinColumnSpacing) : 1;
            double top = items.TransformToVisual(Scroll).TransformPoint(new Point(0, 0)).Y;
            blocks.Add(new PosterBlock(count, columns, top, items.ActualHeight));
        }
        return blocks;
    }

    private int PosterWidth => _layout == HistoryLayout.Grid ? 400 : 128;

    private void OnPosterChanged(string path, string? poster) => DispatcherQueue.TryEnqueue(() =>
    {
        if (_allRows.FirstOrDefault(x => HomeLead.IsSameMedia(x.Row.Path, path)).Row is not { } row)
            return;
        if (poster is null)
            row.Poster = null;
        else if (_history.Get(path)?.PosterPath == poster) // else it went meanwhile
            row.Poster = PosterImage.Load(poster, PosterWidth);
    });
}
