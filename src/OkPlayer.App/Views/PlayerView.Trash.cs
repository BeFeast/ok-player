using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>What the player does for "Move to Trash" in History.</summary>
public sealed partial class PlayerView
{
    private void WireTrash()
    {
        HistorySurface.ClosePlayback = CloseForTrash;
        HistorySurface.Trashed += DropFromQueues;
    }

    /// <summary>Windows cannot move a file that the engine has open.</summary>
    private bool CloseForTrash(string path)
    {
        if (!Vm.HasMedia || !HomeLead.IsSameMedia(path, _currentPath))
            return false;
        CloseFile();
        return true;
    }

    /// <summary>The queues must not come to a file that is gone. What plays goes on.</summary>
    private void DropFromQueues(string path)
    {
        bool dropped = _playlist?.RemoveMedia(path) == true;
        _lanes.Parked?.Queue?.RemoveMedia(path);
        if (dropped)
            RebuildUpNext();
    }
}
