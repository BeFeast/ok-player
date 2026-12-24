using System;
using System.Collections.Generic;
using System.Linq;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>History knows a file by its path, so one file must not have two.</summary>
internal static class HistoryNames
{
    /// <summary>The saved entries with those that were named with <c>..</c> under the plain name of their file.
    /// Two entries of one file become one.</summary>
    /// <param name="merge">One entry out of the moved one and the one already there, or null.</param>
    public static Dictionary<string, FileRecord> OnePerFile(
        Dictionary<string, FileRecord> saved, Func<FileRecord, FileRecord?, FileRecord> merge)
    {
        var records = new Dictionary<string, FileRecord>(saved, StringComparer.OrdinalIgnoreCase);
        foreach (string old in records.Keys.ToList())
        {
            string path = ParentSteps.Drop(old);
            if (path != old && records.Remove(old, out var record))
                records[path] = merge(record, records.GetValueOrDefault(path));
        }
        return records;
    }
}
