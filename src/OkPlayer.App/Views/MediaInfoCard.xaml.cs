using System;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OkPlayer.App.ViewModels;

namespace OkPlayer.App.Views;

/// <summary>The Media-info card (design band 13) — two tabs (Streams · Statistics). Bound to a
/// <see cref="MediaInfoViewModel"/> via DataContext; raises Close/Copy for the host to handle.</summary>
public sealed partial class MediaInfoCard : UserControl
{
    public event EventHandler? CloseRequested;
    public event EventHandler? CopyRequested;

    public MediaInfoCard()
    {
        InitializeComponent();
        DataContextChanged += (_, _) => UpdateTabs();
        UpdateTabs();
    }

    private MediaInfoViewModel? Vm => DataContext as MediaInfoViewModel;

    private void OnStreamsTab(object sender, RoutedEventArgs e) { if (Vm is { } vm) { vm.StreamsActive = true; UpdateTabs(); } }
    private void OnStatsTab(object sender, RoutedEventArgs e) { if (Vm is { } vm) { vm.StreamsActive = false; UpdateTabs(); } }
    private void OnClose(object sender, RoutedEventArgs e) => CloseRequested?.Invoke(this, EventArgs.Empty);
    private void OnCopyAll(object sender, RoutedEventArgs e) => CopyRequested?.Invoke(this, EventArgs.Empty);

    private void UpdateTabs()
    {
        bool streams = Vm?.StreamsActive ?? true;
        StreamsTab.IsChecked = streams;
        StatsTab.IsChecked = !streams;
    }
}
