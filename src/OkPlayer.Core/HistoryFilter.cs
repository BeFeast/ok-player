using System;
using OkPlayer.App.Services;

namespace OkPlayer.Core;

/// <summary>Which entries History lists. As on Linux, and <see cref="Missing"/> for files that are gone.</summary>
public enum HistoryFilter { All, Videos, YouTube, Audio, Finished, Missing }

/// <summary>What of an entry decides whether History lists it.</summary>
/// <param name="Path">The history key: a file path or an address.</param>
/// <param name="Title">The name its row shows.</param>
/// <param name="Folder">The place its row shows (<see cref="HistoryFormat.FolderLabel"/>).</param>
/// <param name="Finished">Watched or heard to the end.</param>
/// <param name="Missing">Its file is proven gone.</param>
public readonly record struct HistoryEntry(string Path, string Title, string Folder, bool Finished, bool Missing);

/// <summary>What History says when it lists nothing, and which conditions the viewer can drop there.</summary>
public sealed record HistoryNothing(string Title, string Body, bool OffersClearSearch = false, bool OffersShowAll = false);

/// <summary>The filter and the search of the History page. An entry is listed when it passes both.</summary>
public sealed class HistorySelection
{
    public HistoryFilter Filter { get; set; }

    /// <summary>What was typed. Spaces around it don't count.</summary>
    public string Query { get; set; } = string.Empty;

    private string Search => Query.Trim();

    public bool IsSearching => Search.Length > 0;

    /// <summary>List everything: History is opened anew, or has to show one certain entry.</summary>
    public void Reset()
    {
        Filter = HistoryFilter.All;
        Query = string.Empty;
    }

    /// <summary>The entries changed. The filter stays, unless there is no longer a button to leave it with: an empty
    /// History shows none, and Missing is offered only while a file is missing.</summary>
    public void Settle(int total, int missing)
    {
        if (total == 0 || (Filter == HistoryFilter.Missing && missing == 0))
            Filter = HistoryFilter.All;
    }

    public bool Shows(HistoryEntry entry) => PassesFilter(entry) && PassesSearch(entry);

    /// <summary>The rules of Linux (<c>history_view.rs</c>): Videos is all that is not sound, so YouTube is in it too.
    /// What is sound goes by the extension alone, as in the shared core, also on a network drive.</summary>
    private bool PassesFilter(HistoryEntry entry) => Filter switch
    {
        HistoryFilter.Videos => !IsAudio(entry.Path),
        HistoryFilter.YouTube => entry.Path.Contains("youtube.com", StringComparison.Ordinal)
            || entry.Path.Contains("youtu.be", StringComparison.Ordinal)
            || entry.Folder.Equals("YouTube", StringComparison.OrdinalIgnoreCase),
        HistoryFilter.Audio => IsAudio(entry.Path),
        HistoryFilter.Finished => entry.Finished,
        HistoryFilter.Missing => entry.Missing,
        _ => true,
    };

    private static bool IsAudio(string path) => !path.Contains("://", StringComparison.Ordinal) && MediaFormats.IsAudio(path);

    /// <summary>The rule of the shared core (<c>recents_shelf::search</c>): the title, the shown place, or the whole path
    /// or address.</summary>
    private bool PassesSearch(HistoryEntry entry)
    {
        string search = Search;
        return entry.Title.Contains(search, StringComparison.OrdinalIgnoreCase)
            || entry.Folder.Contains(search, StringComparison.OrdinalIgnoreCase)
            || entry.Path.Contains(search, StringComparison.OrdinalIgnoreCase);
    }

    /// <summary>What to say when no entry passes: whether History itself is empty, or the filter, or the search.</summary>
    /// <param name="total">All entries, whether listed or not.</param>
    /// <param name="hadEntries">There were some before.</param>
    public HistoryNothing Nothing(int total, bool hadEntries)
    {
        if (total == 0)
            return hadEntries
                ? new("History cleared", "Nothing left to show. New files you open will start a fresh history.")
                : new("Nothing here yet", "Files you open will show up here \u2014 in progress, finished, and everything in between.");
        if (IsSearching)
            return Filter == HistoryFilter.All
                ? new("No matches", $"Nothing in your history matches \u201C{Search}\u201D.", OffersClearSearch: true)
                : new("No matches", $"Nothing under {Filter} matches \u201C{Search}\u201D.", OffersClearSearch: true, OffersShowAll: true);
        var (title, body) = Filter switch
        {
            HistoryFilter.Videos => ("No videos", "There are no videos in your history."),
            HistoryFilter.YouTube => ("No YouTube videos", "There are no YouTube videos in your history."),
            HistoryFilter.Audio => ("No audio", "There are no audio files in your history."),
            HistoryFilter.Finished => ("Nothing finished", "Nothing in your history was played to the end yet."),
            _ => ("Nothing to show", "Nothing in your history fits this filter."),
        };
        return new(title, body, OffersShowAll: true);
    }
}
