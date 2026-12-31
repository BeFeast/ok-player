using System.Globalization;

namespace OkPlayer.Core;

/// <summary>The numbers of the tracks to play: -1 for none, null where libmpv chooses.</summary>
public sealed record TrackChoice(int? Audio = null, int? Subtitle = null, int? SecondSubtitle = null)
{
    /// <summary>In place of a number, once a file has loaded: libmpv chooses again.</summary>
    public const int Auto = int.MinValue;

    /// <summary>This one, and <paramref name="other"/> where it says nothing.</summary>
    public TrackChoice Or(TrackChoice other) =>
        new(Audio ?? other.Audio, Subtitle ?? other.Subtitle, SecondSubtitle ?? other.SecondSubtitle);

    /// <summary>The options of <c>loadfile</c> for this file alone, or null when there are none. Not to be set after the
    /// command: the file before may still play then, and a track it does not have means "no" for the next one. libmpv forgets
    /// the numbers when the viewer had chosen a track of another file by hand, so <see cref="Among"/> follows.</summary>
    public string? LoadOptions
    {
        get
        {
            string options = string.Join(',', All.Select(track => $"{track.Name}={Text(track.Number)}"));
            return options.Length > 0 ? options : null;
        }
    }

    /// <summary>What to set once the file has loaded. A track it does not have is left out: it would turn the others off.</summary>
    public IReadOnlyList<(string Name, string Value)> Among(IEnumerable<long> audio, IEnumerable<long> subtitles)
    {
        var (sounds, texts) = (audio.ToHashSet(), subtitles.ToHashSet());
        return [.. All.Where(track => track.Number < 0 || (track.Name == "aid" ? sounds : texts).Contains(track.Number))
            .OrderBy(track => track.Number == Auto) // it does not choose what the second subtitles have
            .Select(track => (track.Name, Text(track.Number)))];
    }

    // 0 means nothing here, and "auto" to libmpv.
    private IEnumerable<(string Name, int Number)> All =>
        new[] { ("aid", Audio), ("sid", Subtitle), ("secondary-sid", SecondSubtitle) }
            .Where(track => track.Item2 is < 0 or > 0).Select(track => (track.Item1, track.Item2!.Value));

    private static string Text(int number) => number == Auto ? "auto" : number < 0 ? "no" : number.ToString(CultureInfo.InvariantCulture);
}

/// <summary>What the viewer has changed for the film that is open. When the same film has to be loaded once more, it is to go
/// on as it was; every load begins with the defaults.</summary>
public sealed record FilmLook
{
    // Null where the viewer has not changed them: then they are as the settings say by the time the film is there again.
    public double? Speed { get; init; }
    public double? SubtitleScale { get; init; }

    /// <summary>What the viewer has made of a setting for this film.</summary>
    public static double? Changed(double now, double setting) => Math.Abs(now - setting) < 0.001 ? null : now;

    /// <summary>Degrees: 0, 90, 180 or 270.</summary>
    public int Rotation { get; init; }

    /// <summary>"no" is the one of the film.</summary>
    public string Aspect { get; init; } = "no";

    /// <summary>The video fills the window.</summary>
    public bool Fill { get; init; }

    /// <summary>Seconds.</summary>
    public double SubtitleDelay { get; init; }

    // Of the A-B loop, in seconds, or null.
    public double? LoopFrom { get; init; }
    public double? LoopTo { get; init; }

    // The numbers of the chosen tracks, -1 for none, or null when that is not known.
    public int? Audio { get; init; }
    public int? Subtitle { get; init; }
    public int? SecondSubtitle { get; init; }

    // The file of the chosen one when the viewer has added it. Its number depends on the files before it.
    public string? SubtitleFile { get; init; }
    public string? SecondSubtitleFile { get; init; }

    // In memory only, for a private return to the same edition without another download.
    internal IReadOnlyDictionary<string, string>? ServerText { get; init; }

    /// <summary>The files the viewer has added, in that order.</summary>
    public IReadOnlyList<string> SubtitleFiles { get; init; } = [];

    /// <summary>The film was left like this in a private session, or was open in one. It does not serve to open the film anew
    /// after that.</summary>
    public bool OfSession { get; init; }

    /// <summary>For libmpv, once the film is being loaded and the defaults are set. What the viewer has not changed is left
    /// out: it may come from their mpv.conf.</summary>
    public IReadOnlyList<(string Name, string Value)> Properties
    {
        get
        {
            var all = new List<(string, string)>();
            if (Speed is { } speed) all.Add(("speed", Text(speed)));
            if (SubtitleScale is { } scale) all.Add(("sub-scale", Text(scale)));
            if (Rotation != 0) all.Add(("video-rotate", Text(Rotation)));
            if (Aspect != "no") all.Add(("video-aspect-override", Aspect));
            if (Fill) all.Add(("panscan", "1"));
            return all;
        }
    }

    /// <summary>The same once the film has loaded. libmpv drops these with the file before, which may still be there until
    /// then.</summary>
    public IReadOnlyList<(string Name, string Value)> OnceLoaded =>
    [
        ("sub-delay", Text(SubtitleDelay)),
        ("ab-loop-a", LoopFrom is { } from ? Text(from) : "no"), ("ab-loop-b", LoopTo is { } to ? Text(to) : "no"),
    ];

    /// <summary>The tracks that are of the film itself.</summary>
    public TrackChoice OfFilm => new(
        Audio, SubtitleFile is null ? Subtitle : null, SecondSubtitleFile is null ? SecondSubtitle : null);

    /// <summary>The chosen subtitles once <see cref="SubtitleFiles"/> are there again. One whose file is gone is left to
    /// libmpv.</summary>
    /// <param name="subtitles">The numbers and files of the subtitle tracks there are now.</param>
    public TrackChoice WithFiles(IReadOnlyList<(long Number, string? File)> subtitles)
    {
        return new(null, Find(SubtitleFile, Subtitle), Find(SecondSubtitleFile, SecondSubtitle));

        int? Find(string? file, int? number) => file is null ? number
            // The viewer may have added the same file twice.
            : subtitles.Where(track => track.File == file).OrderByDescending(track => track.Number == number)
                .Select(track => (int?)track.Number).FirstOrDefault();
    }

    private static string Text(double value) => value.ToString(CultureInfo.InvariantCulture);
}

/// <summary>A sound or a subtitle of a file.</summary>
/// <param name="File">Where it is from, when that is a file of its own.</param>
public sealed record MediaTrack(long Number, string? Language = null, bool Default = false, bool External = false, string? File = null);

/// <summary>A track the viewer has chosen by hand, or -1 for none.</summary>
/// <param name="Among">All that the file had to choose from.</param>
/// <param name="Recorded">It is from History: the viewer goes on with a series where they have left it.</param>
/// <param name="OfSession">It was chosen in a private session. It goes on in the queue of that, and nowhere else.</param>
public sealed record HandTrack(int Number, IReadOnlyList<MediaTrack> Among, bool Recorded = false, bool OfSession = false)
{
    /// <summary>The number for a file with these tracks. "None" fits every file, as in libmpv.</summary>
    internal int? For(IReadOnlyList<MediaTrack> tracks) => Number < 0 || Among.SequenceEqual(tracks) ? Number : null;
}

/// <summary>What the viewer has chosen by hand. The next entries of the queue go on with it.</summary>
public sealed record HandTracks(HandTrack? Audio = null, HandTrack? Subtitle = null, HandTrack? SecondSubtitle = null)
{
    internal TrackChoice For(IReadOnlyList<MediaTrack> sounds, IReadOnlyList<MediaTrack> texts) =>
        new(Audio?.For(sounds), Subtitle?.For(texts), SecondSubtitle?.For(texts));

    /// <summary>Without what was chosen in a private session.</summary>
    /// <param name="before">What there was before that. It serves where nothing else was chosen since.</param>
    public HandTracks Outside(HandTracks? before = null) =>
        new(Of(Audio, before?.Audio), Of(Subtitle, before?.Subtitle), Of(SecondSubtitle, before?.SecondSubtitle));

    private static HandTrack? Of(HandTrack? now, HandTrack? before) => now is null or { OfSession: true } ? before : now;
}

/// <summary>How the viewer has left a film whose title waits, for when it opens again.</summary>
public sealed record FilmLeft(FilmLook? Look, HandTracks? ByHand);

/// <summary>How a file is opened: see <see cref="FilmTracks.Next"/>.</summary>
/// <param name="Choice">Its own tracks: from a launch, from History, or those it had a moment ago.</param>
/// <param name="ByHand">What the entries after it go on with.</param>
/// <param name="Follows">This one goes on with that too.</param>
/// <param name="First">The tracks to load it with.</param>
/// <param name="Recorded">Its own are from History.</param>
public sealed record FilmOpen(
    TrackChoice Choice, FilmLook? Look, HandTracks ByHand, bool Follows, TrackChoice First, bool Recorded);

/// <summary>The tracks of the film that is open: which are to play, and the subtitle files the viewer adds. libmpv answers for
/// each file in the order they were given to it, perhaps when another film is open. Call it from the UI thread.</summary>
public sealed class FilmTracks
{
    private readonly List<string> _files = [];
    private readonly Queue<(string Path, int Film, bool Again)> _asked = new();
    private readonly Queue<string> _again = new();
    private FilmLook? _look; // while its files come back
    private FilmLook? _with; // what it was opened with
    private int _film;
    private bool _choseAudio, _choseSubtitle;
    private bool _follows; // it has no tracks of its own, and goes on with those of ByHand
    private bool _recorded; // its own tracks are from History
    private bool _loaded;
    private bool _adds; // a file of the viewer is to be the subtitles
    private TrackChoice _first = new(); // what libmpv was given with it
    private IReadOnlyList<MediaTrack> _sounds = [], _texts = []; // of the last file that loaded

    /// <summary>The files that were loaded.</summary>
    public IReadOnlyList<string> Files => _files;

    /// <summary>The film's own, to be set once it has loaded.</summary>
    public TrackChoice Choice { get; private set; } = new();

    /// <summary>A private session is on.</summary>
    public bool Private { get; set; }

    /// <summary>What the viewer has chosen by hand in this queue. Where they have not, what History had for the last entry that
    /// was watched before: they chose it then.</summary>
    public HandTracks ByHand { get; private set; } = new();

    /// <summary>A file is about to open. Nothing changes before <see cref="Opens"/>.</summary>
    /// <param name="own">What a launch or History has for it.</param>
    /// <param name="recorded">History has tracks for it: it was watched before.</param>
    /// <param name="inQueue">It is an entry of the queue in front, and was not chosen elsewhere.</param>
    /// <param name="look">What the same one had, when it is loaded once more.</param>
    /// <param name="back">What was parked and comes back, or null.</param>
    /// <param name="same">It is what was opened last. When that did not load, this one has what that one was to have.</param>
    /// <param name="anew">The viewer chooses it outside of a private session, so nothing of one goes along.</param>
    public FilmOpen Next(TrackChoice own, bool recorded, bool inQueue, FilmLook? look = null, ParkedLane? back = null, bool same = false,
        bool anew = false)
    {
        if (same && !_loaded)
            look ??= _with;
        if (anew && look is { OfSession: true })
            look = null;
        TrackChoice choice = look?.OfFilm ?? own;
        HandTracks byHand = back is not null ? back.ByHand ?? new() : look is not null || inQueue ? ByHand : new();
        if (anew)
            byHand = byHand.Outside();
        bool follows = inQueue && look is null && back is null;
        // A number that may be wrong is not given along. Loaded takes back one that was.
        return new(choice, look, byHand, follows, follows ? Following(choice, byHand, recorded) : choice, recorded && look is null);
    }

    /// <summary>Its own tracks, and what it does not have from the entries before. History says nothing of the second
    /// subtitles.</summary>
    private TrackChoice Following(TrackChoice own, HandTracks byHand, bool recorded)
    {
        TrackChoice before = byHand.For(_sounds, _texts);
        if (recorded)
            before = new(SecondSubtitle: own.Subtitle < 0 || before.SecondSubtitle == own.Subtitle ? null : before.SecondSubtitle);
        return own.Or(before);
    }

    /// <summary>The queue goes on outside of the private session.</summary>
    /// <param name="before">As for <see cref="HandTracks.Outside"/>.</param>
    public HandTracks DropSession(HandTracks? before = null) => ByHand = ByHand.Outside(before);

    /// <summary>The film that opens next is one that waited.</summary>
    public void Resumes(FilmLeft left) => ByHand = left.ByHand ?? new();

    /// <summary>It is opened.</summary>
    public void Opens(FilmOpen film)
    {
        Opened(film.Choice, film.Look);
        (ByHand, _follows, _first, _recorded) = (film.ByHand, film.Follows, film.First, film.Recorded);
    }

    /// <summary>Another film is opened, or the same once more. Or none.</summary>
    /// <param name="look">What the same one had. Its files are to be added again.</param>
    public void Opened(TrackChoice? choice = null, FilmLook? look = null)
    {
        _film++;
        _files.Clear();
        _again.Clear();
        (Choice, _look, _with, ByHand, _follows) = (choice ?? new(), look, look, new(), false);
        (_first, _recorded, _loaded, _adds) = (Choice, false, false, false);
        (_choseAudio, _choseSubtitle) = (false, false);
        foreach (string file in look?.SubtitleFiles ?? [])
            _again.Enqueue(file);
    }

    /// <summary>It has loaded, with these tracks.</summary>
    /// <returns>What to set.</returns>
    public TrackChoice Loaded(IEnumerable<MediaTrack> sounds, IEnumerable<MediaTrack> texts)
    {
        (_sounds, _texts, _loaded) = (Listed(sounds), Listed(texts), true);
        TrackChoice choice = _follows ? Following(Choice, ByHand, _recorded) : Choice;
        TakeRecorded();
        // A number that came with it is not taken back by libmpv when a song or the like has played since it was chosen.
        return new(
            choice.Audio ?? (_first.Audio > 0 && !_choseAudio ? TrackChoice.Auto : null),
            choice.Subtitle ?? (_first.Subtitle > 0 && !_choseSubtitle ? TrackChoice.Auto : null),
            choice.SecondSubtitle ?? (_first.SecondSubtitle > 0 && !_choseSubtitle ? -1 : null));
    }

    /// <summary>What History had for this one is for the next entries what the viewer chose, unless they have chosen something
    /// since.</summary>
    private void TakeRecorded()
    {
        if (!_recorded || !_loaded)
            return;
        ByHand = ByHand with
        {
            Audio = Choice.Audio < 0 ? ByHand.Audio : Of(ByHand.Audio, Choice.Audio, _sounds),
            Subtitle = Of(ByHand.Subtitle, Choice.Subtitle, _texts),
        };

        // "None" of a file that has none says nothing.
        static HandTrack? Of(HandTrack? before, int? number, IReadOnlyList<MediaTrack> tracks) =>
            (before is null or { Recorded: true }) && number is { } own && (own < 0 ? tracks.Count > 0 : tracks.Any(track => track.Number == own))
                ? new(own, tracks, Recorded: true) : before;
    }

    /// <summary>History was read only now, and has this for the film.</summary>
    public void Remembered(TrackChoice choice)
    {
        _recorded |= choice is not { Audio: null, Subtitle: null };
        Choice = Choice.Or(new(_choseAudio ? null : choice.Audio, _choseSubtitle ? null : choice.Subtitle));
        TakeRecorded();
    }

    /// <summary>The viewer chooses a sound. The subtitles stay as they are, also those that are still to come back.</summary>
    /// <param name="sounds">All there are.</param>
    public void ChoseAudio(long number, IEnumerable<MediaTrack> sounds)
    {
        (Choice, _choseAudio) = (Choice with { Audio = null }, true);
        ByHand = ByHand with { Audio = new((int)number, Listed(sounds), OfSession: Private) };
    }

    /// <summary>The viewer chooses a subtitle, or -1 for none. No other is chosen or added for them any more. The sound stays
    /// as it is.</summary>
    /// <param name="texts">All there are.</param>
    /// <param name="second">It is the one above the other.</param>
    public void ChoseSubtitle(long number, IEnumerable<MediaTrack> texts, bool second = false)
    {
        EndSubtitles();
        MediaTrack[] all = [.. texts];
        // The next episode does not have a file of the viewer.
        _adds &= second;
        HandTrack? chosen = all.Any(track => track.Number == number && IsAdded(track)) ? null : new((int)number, Listed(all), OfSession: Private);
        ByHand = second ? ByHand with { SecondSubtitle = chosen } : ByHand with { Subtitle = chosen };
    }

    /// <summary>The viewer adds a file, which is chosen then.</summary>
    public void AddsSubtitle()
    {
        EndSubtitles();
        _adds = true;
    }

    private void EndSubtitles()
    {
        (Choice, _look, _choseSubtitle) = (new(Choice.Audio), null, true);
        _again.Clear();
    }

    private bool IsAdded(MediaTrack track) =>
        Jellyfin.ServerSubtitles.IsKey(track.File) || (track.File is { } file && _files.Contains(file));

    private IReadOnlyList<MediaTrack> Listed(IEnumerable<MediaTrack> tracks) =>
        [.. tracks.Where(track => !IsAdded(track)).Select(track => track with { File = null })]; // each episode has its own

    /// <summary>libmpv was asked to load this file.</summary>
    /// <param name="again">It is from <see cref="NextAgain"/>.</param>
    public void Asked(string path, bool again = false) => _asked.Enqueue((path, _film, again));

    /// <summary>libmpv has answered.</summary>
    /// <returns>Which file that was, and whether the viewer has just added it. Null when nothing was asked.</returns>
    public (string Path, bool Again)? Answered(bool loaded)
    {
        if (!_asked.TryDequeue(out var file))
            return null;
        if (file.Film == _film && loaded)
        {
            _files.Add(file.Path);
            if (_adds && !file.Again)
                ByHand = ByHand with { Subtitle = null }; // the next episode does not have it
        }
        return (file.Path, file.Again);
    }

    /// <summary>The film has loaded once more, and the files of the viewer are not all back.</summary>
    public bool Returns => _look is not null;

    /// <summary>The next file to add again. One at a time, so that the tracks have their old order.</summary>
    public string? NextAgain() => _again.TryDequeue(out string? file) ? file : null;

    /// <summary>The list of tracks was read again.</summary>
    /// <param name="subtitles">As for <see cref="FilmLook.WithFiles"/>.</param>
    /// <returns>What to set now that every file has had its turn, or nothing.</returns>
    public TrackChoice Returned(IReadOnlyList<(long Number, string? File)> subtitles)
    {
        if (_look is not { } look || _again.Count > 0 || _asked.Any(file => file.Again && file.Film == _film))
            return new();
        _look = null;
        return look.WithFiles(subtitles);
    }
}
