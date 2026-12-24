using System;
using System.Collections.Generic;

namespace OkPlayer.Core;

/// <summary>Finds what XAML finds in a dictionary that others are merged into: its own entry first, then the dictionary
/// that was merged last. WinUI's own dictionary is merged first and has some of the same keys, so any other order returns
/// a brush that nothing on the screen uses.</summary>
public static class MergedLookup
{
    /// <param name="own">What the dictionary has itself, or null.</param>
    /// <param name="merged">The dictionaries merged into it, in their order.</param>
    public static TValue? Find<TDictionary, TValue>(
        TDictionary dictionary, Func<TDictionary, TValue?> own, Func<TDictionary, IList<TDictionary>> merged)
        where TValue : class
    {
        if (own(dictionary) is { } found)
            return found;
        IList<TDictionary> others = merged(dictionary);
        for (int i = others.Count - 1; i >= 0; i--)
            if (Find(others[i], own, merged) is { } inner)
                return inner;
        return null;
    }
}
