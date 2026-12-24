namespace OkPlayer.Core.Library;

/// <summary>What the Library window says.</summary>
public static class LibraryText
{
    public static string Videos(int count) => count == 1 ? "1 video" : $"{count} videos";

    /// <summary>Under the name of a chosen folder. One that is away is never called empty.</summary>
    public static string Caption(LibraryFolder folder)
    {
        string? state = folder.State switch
        {
            FolderState.Waiting => "Waiting for this disk or server\u2026",
            FolderState.Reading => "Reading\u2026",
            FolderState.Partial => "Some of it could not be read",
            FolderState.Unavailable => "Unavailable",
            FolderState.Denied => "No access",
            FolderState.Missing => "Not found",
            _ => null,
        };
        return state is null ? folder.Videos == 0 ? "No videos" : Videos(folder.Videos)
            : folder.Videos == 0 ? state : $"{state} \u00B7 {Videos(folder.Videos)}";
    }

    /// <summary>In place of the list when a chosen folder has nothing to show.</summary>
    public static string Empty(FolderState state) => state switch
    {
        FolderState.Waiting => "This disk or server has not answered yet. Its videos are listed as soon as it does.",
        FolderState.Reading => "Looking for videos\u2026",
        FolderState.Partial => "No videos were found, but some of this folder could not be read.",
        FolderState.Unavailable => "This folder is unavailable. Connect its disk or server, then refresh.",
        FolderState.Denied => "Windows does not let you open this folder.",
        FolderState.Missing => "This folder is not there any more. It may have been moved or renamed.",
        _ => "There are no videos in this folder.",
    };

    internal static string Subfolder(int videos, bool available, bool unread)
    {
        string? note = !available ? "Unavailable" : unread ? "Some of it could not be read" : null;
        return note is null ? Videos(videos) : videos == 0 ? note : $"{note} \u00B7 {Videos(videos)}";
    }

    internal static string Problem(LinkProblem problem) => problem switch
    {
        LinkProblem.Missing => "The original is no longer there",
        LinkProblem.Denied => "No access",
        LinkProblem.OtherServer => "Leads to another server. Add that folder by itself to see it",
        _ => "Unavailable",
    };

    internal static string WhyNot(string name, LinkProblem problem) => problem switch
    {
        LinkProblem.Missing => $"\u201C{name}\u201D is no longer there. Refresh to see what is.",
        LinkProblem.Denied => $"No access to \u201C{name}\u201D.",
        LinkProblem.OtherServer => $"\u201C{name}\u201D leads to a server that is not in your library.",
        _ => $"The disk or server with \u201C{name}\u201D does not answer.",
    };
}
