using System;
using System.Collections.Generic;

namespace OkPlayer.Core;

/// <summary>Whether two paths name the same media, for sets and dictionaries (<see cref="HomeLead.IsSameMedia"/>):
/// addresses differ by case, as the ids of YouTube videos do. Windows paths don't.</summary>
internal sealed class MediaPathComparer : IEqualityComparer<string>
{
    public static readonly MediaPathComparer Instance = new();
    public bool Equals(string? x, string? y) => x is null || y is null ? x == y : HomeLead.IsSameMedia(x, y);
    public int GetHashCode(string path) => StringComparer.OrdinalIgnoreCase.GetHashCode(path);
}
