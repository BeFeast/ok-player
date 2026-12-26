using System;
using System.Collections.Generic;
using System.Linq;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>History knows a file by its path, so one file must not have two.</summary>
internal static class HistoryNames
{
    /// <summary>Moves the entries that were named with <c>..</c> or with <c>/</c> to the plain name of their file, in the same
    /// dictionary. Two entries of one file become one. What counts as the same name is the dictionary's to say.</summary>
    /// <param name="merge">One entry out of the moved one and the one already there, or null.</param>
    public static Dictionary<string, FileRecord> OnePerFile(
        Dictionary<string, FileRecord> records, Func<FileRecord, FileRecord?, FileRecord> merge)
    {
        foreach (string old in records.Keys.ToList())
        {
            string path = ParentSteps.Drop(old);
            if (path != old && records.Remove(old, out var record))
                records[path] = merge(record, records.GetValueOrDefault(path));
        }
        return records;
    }
}
