using System;
using OkPlayer.Core;

namespace OkPlayer.App.Views;

/// <summary>What the player does for "Move to Trash" in History.</summary>
public sealed partial class PlayerView
{
    private void WireTrash()
    {
        HistorySurface.ClosePlayback = CloseForTrash;
        HistorySurface.DropFromQueues = DropFromQueues;
        HistorySurface.DroppedFromQueues = _queueResume.FilesLeft;
        HistorySurface.LongToastRequested += ShowToast;
    }

    /// <summary>Close the file if it plays.</summary>
    /// <returns>What opens it again, unless the viewer has opened something meanwhile. Null when it does not
    /// play.</returns>
    private Func<bool>? CloseForTrash(string path)
    {
        if (!Vm.HasMedia || !HomeLead.IsSameMedia(path, _currentPath))
            return null;
        ParkedLane? closed = FrontLane(evenAtTheEnd: true);
        Unload(); // the viewer chose this in History, so what was chosen to play next still comes
        int chosen = _opens.Choice;
        return () => closed is not null && !_viewUnloaded && !MediaActive && chosen == _opens.Choice && Reopen(closed);
    }

    /// <summary>Neither the queue in front nor what waits may lead to a file that is gone. What plays goes on.</summary>
    private void DropFromQueues(string path)
    {
        if (_playlist?.RemoveMedia(path) == true)
            RebuildUpNext();
        if (_lanes.RemoveMedia(path))
            ApplyPage(); // the way back to it goes
        _queueReturn.RemoveMedia(path);
    }
}
