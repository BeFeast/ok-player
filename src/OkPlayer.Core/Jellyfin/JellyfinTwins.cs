using System.Text;
using System.Text.RegularExpressions;

namespace OkPlayer.Core.Jellyfin;

/// <summary>A file of this computer that Home shows.</summary>
/// <param name="Path">The history key. An address is never the twin of a film on the server.</param>
/// <param name="Title">What History calls it, or null.</param>
/// <param name="Duration">In seconds; 0 when it is not known.</param>
public sealed record LocalFilm(string Path, string? Title, double Duration);

/// <summary>Finds films of the server that are also there as a file, so that Home shows each once. A film too many is
/// better than one that is missing: the name has to say the same, and the lengths must not differ.</summary>
public static partial class JellyfinTwins
{
    /// <summary>What a release adds to the name of a film. Other words make it another film: "Rocky II".</summary>
    private static readonly HashSet<string> ReleaseWords =
    [
        "480p", "576p", "720p", "1080p", "1080i", "2160p", "4k", "uhd", "hdr", "hdr10", "dv", "sdr", "bluray", "blu", "bdrip",
        "brrip", "bdremux", "remux", "web", "webdl", "webrip", "hdtv", "hdrip", "dvd", "dvdrip", "x264", "x265", "h264", "h265",
        "hevc", "av1", "proper", "repack",
    ];

    public static bool Same(JellyfinVideo film, LocalFilm local)
    {
        if (local.Path.Contains("://", StringComparison.Ordinal) || !SameLength(film.Duration, local.Duration))
            return false;
        string file = local.Path[(local.Path.LastIndexOfAny(['\\', '/']) + 1)..];
        if (MediaFormats.IsMedia(file))
            file = Path.GetFileNameWithoutExtension(file);
        return Names(film, file) || (local.Title is { } title && Names(film, title));
    }

    /// <summary>The films no local one stands for.</summary>
    public static IReadOnlyList<JellyfinVideo> Without(IReadOnlyList<JellyfinVideo> films, IReadOnlyList<LocalFilm> locals) =>
        [.. films.Where(film => !locals.Any(local => Same(film, local)))];

    /// <summary>An unknown length says nothing. Two copies of one film may differ by a logo or the credits.</summary>
    private static bool SameLength(double one, double other) =>
        !(one > 0) || !(other > 0) || Math.Abs(one - other) <= Math.Max(30, 0.01 * Math.Max(one, other));

    private static bool Names(JellyfinVideo film, string name)
    {
        var words = Words(name);
        if (film is { Series.Length: > 0, Season: { } season, Episode: { } episode })
        {
            int at = After(words, film.Series);
            if (at == 0 && TrailingYear().Replace(film.Series, "") is { Length: > 0 } series) // "Doctor Who (2005)"
                at = After(words, series);
            if (at > 0 && at < words.Count && IsYear(words[at]))
                at++;
            return at > 0 && at < words.Count && Episode().Match(words[at]) is { Success: true } number
                && long.Parse(number.Groups[1].Value) == season && long.Parse(number.Groups[2].Value) == episode;
        }
        int rest = After(words, film.Title);
        if (rest == 0)
            return false;
        if (rest == words.Count)
            return true;
        // A film made again has the same name and another year. Sources disagree by one.
        return IsYear(words[rest])
            ? film.Year is not { } year || Math.Abs(long.Parse(words[rest]) - year) <= 1
            : ReleaseWords.Contains(words[rest]);
    }

    /// <summary>The place after the words of the title, or 0 when the name does not begin with them.</summary>
    private static int After(List<string> words, string title)
    {
        var first = Words(title);
        return first.Count > 0 && words.Count >= first.Count && words.Take(first.Count).SequenceEqual(first) ? first.Count : 0;
    }

    /// <summary>Letters and digits, without accents: "Am\u00E9lie (2001)" is "amelie", "2001". An apostrophe does not part a
    /// word.</summary>
    private static List<string> Words(string text)
    {
        var words = new List<string>();
        var word = new StringBuilder();
        foreach (char c in text)
        {
            if (char.IsLetterOrDigit(c))
                word.Append(Plain(char.ToLowerInvariant(c)));
            else if (c is not ('\'' or '\u2019') && char.GetUnicodeCategory(c) != System.Globalization.UnicodeCategory.NonSpacingMark)
                End();
        }
        End();
        return words;

        void End()
        {
            if (word.Length > 0)
                words.Add(word.ToString());
            word.Clear();
        }
    }

    // string.Normalize does nothing here: the app runs without the culture data (InvariantGlobalization).
    private static readonly string[] Accented =
    [
        "a\u00E0\u00E1\u00E2\u00E3\u00E4\u00E5\u0101\u0103\u0105", "c\u00E7\u0107\u010D", "d\u010F\u0111",
        "e\u00E8\u00E9\u00EA\u00EB\u0113\u0117\u0119\u011B", "g\u011F", "i\u00EC\u00ED\u00EE\u00EF\u012B\u012F\u0131",
        "l\u013A\u013E\u0142", "n\u00F1\u0144\u0148", "o\u00F2\u00F3\u00F4\u00F5\u00F6\u00F8\u014D\u0151", "r\u0155\u0159",
        "s\u015B\u015F\u0161\u0219", "t\u0163\u0165\u021B", "u\u00F9\u00FA\u00FB\u00FC\u016B\u016F\u0171\u0173", "y\u00FD\u00FF",
        "z\u017A\u017C\u017E", "\u0435\u0451", "\u0438\u0439",
    ];

    private static readonly Dictionary<char, char> PlainLetters =
        Accented.SelectMany(letters => letters[1..].Select(letter => (letter, letters[0]))).ToDictionary(pair => pair.letter, pair => pair.Item2);

    private static char Plain(char letter) => PlainLetters.GetValueOrDefault(letter, letter);

    private static bool IsYear(string word) => word.Length == 4 && word.All(char.IsAsciiDigit) && word[..2] is "19" or "20";

    [GeneratedRegex(@"\s*\((19|20)[0-9]{2}\)\s*$", RegexOptions.CultureInvariant)]
    private static partial Regex TrailingYear();

    [GeneratedRegex(@"^s?([0-9]{1,4})[ex]([0-9]{1,4})$", RegexOptions.CultureInvariant)]
    private static partial Regex Episode();
}
