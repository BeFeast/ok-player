using System.Linq;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>Marks the songs whose karaoke is kept on this computer.</summary>
public sealed partial class HistoryView
{
    /// <summary>Look in the cache, on another thread, and mark the rows in place.</summary>
    private async void MarkKaraoke()
    {
        var rows = _allRows.Select(x => x.Row)
            .Where(row => row.IsAvailable && !row.IsOnline && MediaFormats.IsAudio(row.Path)).ToList();
        if (rows.Count == 0)
            return;
        var finished = await App.Karaoke.FinishedAsync(rows.Select(row => row.Path).ToList());
        foreach (var row in rows)
            row.HasKaraoke = finished.Contains(row.Path);
    }
}
