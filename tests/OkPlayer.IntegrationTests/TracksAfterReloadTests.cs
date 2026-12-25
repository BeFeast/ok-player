using System.Collections.Concurrent;
using OkPlayer.Core;
using OkPlayer.Mpv;
using Xunit.Abstractions;

namespace OkPlayer.IntegrationTests;

/// <summary>Which tracks play when the next film is loaded, and when the same one is loaded once more with the subtitle files of
/// the viewer (<see cref="FilmLook"/>, <see cref="FilmTracks"/>). A copy of libmpv in a test cannot say so; this asks the real
/// one, by the commands of the player.</summary>
[Trait("Category", "Integration")]
public sealed class TracksAfterReloadTests : IDisposable
{
    private const ulong SubtitleReply = 77;
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(15);

    private readonly ITestOutputHelper _out;
    private readonly string _folder = Directory.CreateTempSubdirectory("okp-tracks-").FullName;
    private readonly MpvContext _mpv = new();
    private readonly BlockingCollection<bool> _loaded = new(), _answers = new();
    private readonly FilmTracks _player = new();
    private readonly string _film, _two, _other;

    public TracksAfterReloadTests(ITestOutputHelper output)
    {
        _out = output;
        // The film has a track of its own, and a file beside it that libmpv finds by itself.
        string fixtures = Path.Combine(AppContext.BaseDirectory, "fixtures");
        _film = Path.Combine(_folder, "film.mkv");
        File.Copy(Path.Combine(fixtures, "subtest_text.mkv"), _film);
        File.Copy(Path.Combine(fixtures, "subtest.srt"), Path.Combine(_folder, "film.srt"));
        // Two sounds and two subtitles, and the second of each is the one to begin with.
        (_two, _other) = (Path.Combine(_folder, "two.mkv"), Path.Combine(_folder, "other.mkv"));
        File.Copy(Path.Combine(fixtures, "subtest_tracks.mkv"), _two);
        File.Copy(_two, _other);
        foreach (string name in new[] { "zebra.srt", "apple.srt" })
            File.Copy(Path.Combine(fixtures, "subtest.srt"), Path.Combine(_folder, name));
        File.Copy(Path.Combine(fixtures, "subtest.ass"), Path.Combine(_folder, "marram.ass"));

        _mpv.SetOption("vo", "null");
        _mpv.SetOption("ao", "null");
        _mpv.SetOption("pause", "yes");
        _mpv.SetOption("keep-open", "yes");
        _mpv.FileLoaded += (_, _) => _loaded.Add(true);
        _mpv.CommandReply += (id, ok) =>
        {
            if (id == SubtitleReply)
                _answers.Add(ok);
        };
        _mpv.Initialize();
        _mpv.KeepChoicesToTheirFile();
    }

    public void Dispose()
    {
        _mpv.Dispose();
        Directory.Delete(_folder, recursive: true);
    }

    [Theory]
    [InlineData("zebra.srt", "apple.srt", "marram.ass")] // not in the order of their names
    [InlineData("marram.ass", "film.srt", "apple.srt")] // one that is there already
    [InlineData("apple.srt", "apple.srt", "zebra.srt")] // one of them twice
    public void Every_track_has_the_number_it_had_when_the_film_is_loaded_once_more(params string[] files)
    {
        Load(_film);
        int own = Tracks().Count;
        foreach (string file in files)
            AddByViewer(file);
        List<string> before = Tracks();
        // The first and the last that came with the files. The film and libmpv would not choose them by themselves.
        int first = Number(files[0]), last = Number(files[^1]);
        Assert.NotEqual(first, last);
        Assert.True(before.Count > own);
        Set("sid", last);
        Set("secondary-sid", first);
        var chosen = Chosen();
        Assert.Equal((last.ToString(), first.ToString()), (chosen.Subtitle, chosen.Second));

        LoadAgain(_film);
        _out.WriteLine("before: " + string.Join(" | ", before));
        _out.WriteLine("after:  " + string.Join(" | ", Tracks()));
        Assert.Equal(before, Tracks());
        Assert.Equal(chosen, Chosen());
    }

    [Fact]
    public void The_next_film_begins_with_its_own_tracks()
    {
        Load(_two);
        Assert.Equal(("2", "2", "no"), Chosen());
        LoadAgain(_two); // names all of them
        Load(_other);
        Assert.Equal(("2", "2", "no"), Chosen());

        Load(_two, new(1, -1)); // from History
        Assert.Equal(("1", "no", "no"), Chosen());
        Load(_other);
        Assert.Equal(("2", "2", "no"), Chosen());

        Choose(1, 1, 2);
        Load(_two); // chosen on Home
        Assert.Equal(("2", "2", "no"), Chosen());
    }

    [Fact]
    public void The_next_episodes_go_on_with_what_the_viewer_chose_by_hand()
    {
        string beside = Path.Combine(_folder, "beside.mkv"), last = Path.Combine(_folder, "last.mkv");
        File.Copy(_two, beside);
        File.Copy(_two, last);
        File.Copy(Path.Combine(_folder, "zebra.srt"), Path.Combine(_folder, "beside.srt")); // one track more
        Load(beside);
        var own = Chosen();
        Assert.Equal("2", own.Audio);

        Load(_two);
        Choose(1, 1, 2);
        Load(_other, inQueue: true);
        Assert.Equal(("1", "1", "2"), Chosen());
        Load(_two, new(2, 2), inQueue: true); // it is in History
        Assert.Equal(("2", "2", "no"), Chosen());
        Load(beside, inQueue: true);
        Assert.Equal(("1", own.Subtitle, own.Second), Chosen());
        Load(last, inQueue: true);
        Assert.Equal(("1", "1", "2"), Chosen());
        Load(beside, inQueue: true); // from one that has all of it
        Assert.Equal(("1", own.Subtitle, own.Second), Chosen());

        Choose(1, -1, -1);
        Load(_other, inQueue: true);
        Assert.Equal(("1", "no", "no"), Chosen());
        Load(_film, inQueue: true); // it has no sound
        Assert.Equal(("no", "no"), (Chosen().Subtitle, Chosen().Second));
        Load(_other);
        Assert.Equal(("2", "2", "no"), Chosen());
    }

    /// <summary>libmpv forgets the tracks of the episode then, and does not see that the numbers are of no use for the next
    /// one.</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)] // the tracks are from History
    public void After_a_song_the_next_file_of_other_tracks_has_its_own(bool byHand)
    {
        string song = Path.Combine(_folder, "song.wav"), french = Path.Combine(_folder, "french.mkv");
        MakeSong(song);
        byte[] film = File.ReadAllBytes(_two); // the first sound and the first subtitles in another language
        int[] languages = [.. Enumerable.Range(0, 1000).Where(at => film.AsSpan(at, 3).SequenceEqual("und"u8))];
        Assert.Equal(5, languages.Length); // the picture, two sounds, two subtitles
        "fra"u8.CopyTo(film.AsSpan(languages[1]));
        "fra"u8.CopyTo(film.AsSpan(languages[3]));
        File.WriteAllBytes(french, film);
        Load(french);
        Assert.Equal(("2", "2", "no"), Chosen());

        Load(_two, byHand ? null : new(1, 1));
        if (byHand)
            Choose(1, 1, 2);
        var chosen = Chosen();
        var parked = new ParkedLane(MediaLane.Video, _two, null) { ByHand = _player.ByHand };
        Load(song);
        Load(_two, new(1, 1), back: parked);
        Load(french, inQueue: true);
        Assert.Equal(("2", "2", "no"), Chosen());
        Load(_other, inQueue: true); // of the same series
        Assert.Equal(chosen, Chosen());
    }

    private static void MakeSong(string path)
    {
        const int Rate = 8000, Bytes = Rate * 2 * 5;
        using var wave = new BinaryWriter(File.Create(path));
        wave.Write("RIFF"u8); wave.Write(36 + Bytes); wave.Write("WAVEfmt "u8);
        wave.Write(16); wave.Write((short)1); wave.Write((short)1); wave.Write(Rate); wave.Write(Rate * 2);
        wave.Write((short)2); wave.Write((short)16);
        wave.Write("data"u8); wave.Write(Bytes); wave.Write(new byte[Bytes]);
    }

    /// <summary>The delays and the A-B loop, but not the speed and the volume: the player sets the first for every file, and the
    /// second is the viewer's for all of them.</summary>
    [Fact]
    public void What_was_set_for_one_film_goes_with_it_and_comes_back_with_it()
    {
        (string, string)[] set = [("sub-delay", "-0.25"), ("audio-delay", "0.1"), ("ab-loop-a", "1.5"), ("ab-loop-b", "3"), ("speed", "1.5"), ("volume", "60")];
        string?[] Now() => [.. set.Select(property => _mpv.GetPropertyString(property.Item1))];
        Load(_two);
        string?[] fresh = Now();
        foreach (var (name, value) in set)
            _mpv.Command("set", name, value);
        string?[] chosen = Now();
        Assert.All(chosen.Zip(fresh), pair => Assert.NotEqual(pair.Second, pair.First));

        LoadAgain(_two);
        Assert.Equal([chosen[0], fresh[1], .. chosen[2..]], Now()); // the viewer cannot change the delay of the sound here
        Load(_other);
        Assert.Equal([.. fresh[..4], .. chosen[4..]], Now());
        Load(_two);
        Assert.Equal([.. fresh[..4], .. chosen[4..]], Now());
    }

    /// <summary>Both at once: the delays and the loop end with the episode, and the tracks chosen by hand go on.</summary>
    [Fact]
    public void The_next_episode_has_the_tracks_of_the_viewer_and_none_of_the_delays()
    {
        string[] names = ["sub-delay", "audio-delay", "ab-loop-a", "ab-loop-b"];
        string?[] Now() => [.. names.Select(_mpv.GetPropertyString)];
        Load(_two);
        string?[] fresh = Now();
        Choose(1, 1, 2);
        foreach (var (name, value) in names.Zip(["-0.25", "0.1", "1.5", "3"]))
            _mpv.Command("set", name, value);
        string?[] chosen = Now();
        Assert.All(chosen.Zip(fresh), pair => Assert.NotEqual(pair.Second, pair.First));

        LoadAgain(_two); // as after a song
        Assert.Equal([chosen[0], fresh[1], .. chosen[2..]], Now());
        Assert.Equal(("1", "1", "2"), Chosen());
        Load(_other, inQueue: true);
        Assert.Equal(fresh, Now());
        Assert.Equal(("1", "1", "2"), Chosen());
        Load(_two);
        Assert.Equal(fresh, Now());
        Assert.Equal(("2", "2", "no"), Chosen());
    }

    /// <summary>It has one subtitle and no sound, and still plays when the next one is asked for.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)] // then libmpv forgets the numbers that come with a film of other tracks
    public void The_tracks_from_History_play_after_a_film_that_has_fewer(bool viewerChose)
    {
        Load(_film);
        if (viewerChose)
        {
            AddByViewer("zebra.srt");
            Set("sid", 1);
        }
        Load(_two, new(1, 1, 2));
        Assert.Equal(("1", "1", "2"), Chosen());
    }

    [Fact]
    public void The_second_sound_stays_with_a_subtitle_file_of_the_viewer()
    {
        Load(_two);
        AddByViewer("zebra.srt");
        AddByViewer("apple.srt");
        Set("aid", 1);
        Set("sid", 3);
        LoadAgain(_two);
        Assert.Equal(("1", "3", "no"), Chosen());
    }

    [Fact]
    public void The_chosen_file_comes_back_when_the_one_before_it_is_gone()
    {
        Load(_two);
        AddByViewer("zebra.srt");
        AddByViewer("apple.srt");
        Set("aid", 1);
        Assert.Equal(("1", "4", "no"), Chosen());
        File.Delete(Path.Combine(_folder, "zebra.srt"));
        LoadAgain(_two);
        Assert.Equal(("1", "3", "no"), Chosen());
        Assert.Equal(3, Number("apple.srt"));
    }

    /// <summary>As the player opens a film.</summary>
    private void Load(string film, TrackChoice? choice = null, FilmLook? look = null, bool inQueue = false, ParkedLane? back = null)
    {
        FilmOpen open = _player.Next(choice ?? new(), recorded: choice is not null, inQueue, look, back);
        _mpv.Loadfile(film, open.First.LoadOptions);
        _player.Opens(open);
        Assert.True(_loaded.TryTake(out _, Soon), "The film did not load.");
        Set(_player.Loaded(Listed("audio"), Listed("sub")));
        foreach (var (name, value) in look?.OnceLoaded ?? [])
            _mpv.Command("set", name, value);
        while (_player.NextAgain() is { } file)
            Add(file, again: true);
        Set(_player.Returned([.. Entries("sub").Select(track => (track.Number, track.File))]));
    }

    private void LoadAgain(string film)
    {
        var chosen = Chosen();
        double? Number(string name) => _mpv.GetPropertyDouble(name);
        static int Of(string? number) => number is null or "no" ? -1 : int.Parse(number);
        string? FileOf(string? number) => Entries("sub").FirstOrDefault(track => track.Number == Of(number)).File is { } file
            && _player.Files.Contains(file) ? file : null;
        Load(film, look: new FilmLook
        {
            Audio = Of(chosen.Audio), Subtitle = Of(chosen.Subtitle), SecondSubtitle = Of(chosen.Second),
            SubtitleFile = FileOf(chosen.Subtitle), SecondSubtitleFile = FileOf(chosen.Second),
            SubtitleFiles = [.. _player.Files],
            SubtitleDelay = Number("sub-delay") ?? 0, LoopFrom = Number("ab-loop-a"), LoopTo = Number("ab-loop-b"),
        });
    }

    private void AddByViewer(string file)
    {
        _player.AddsSubtitle();
        Assert.True(Add(Path.Combine(_folder, file), again: false));
    }

    private bool Add(string file, bool again)
    {
        _mpv.CommandAsync(SubtitleReply, "sub-add", file, again ? "auto" : "select");
        _player.Asked(file, again);
        Assert.True(_answers.TryTake(out bool ok, Soon), "libmpv did not answer.");
        _player.Answered(ok);
        return ok;
    }

    private void Set(TrackChoice choice)
    {
        foreach (var (name, value) in choice.Among(Entries("audio").Select(track => track.Number), Entries("sub").Select(track => track.Number)))
            _mpv.Command("set", name, value);
    }

    /// <summary>As the viewer does in the lists of the player.</summary>
    private void Choose(int audio, int subtitle, int second)
    {
        _player.ChoseAudio(audio, Listed("audio"));
        _player.ChoseSubtitle(subtitle, Listed("sub"));
        _player.ChoseSubtitle(second, Listed("sub"), second: true);
        Set(new TrackChoice(audio, subtitle, second));
    }

    private void Set(string name, int track) => _mpv.Command("set", name, track.ToString());

    private (string? Audio, string? Subtitle, string? Second) Chosen() =>
        (_mpv.GetPropertyString("aid"), _mpv.GetPropertyString("sid"), _mpv.GetPropertyString("secondary-sid"));

    private List<(string Type, long Number, string? File)> All()
    {
        var all = new List<(string, long, string?)>();
        long count = _mpv.GetPropertyLong("track-list/count") ?? 0;
        for (long i = 0; i < count; i++)
            all.Add((_mpv.GetPropertyString($"track-list/{i}/type")!, _mpv.GetPropertyLong($"track-list/{i}/id") ?? 0,
                _mpv.GetPropertyString($"track-list/{i}/external-filename")));
        return all;
    }

    private IEnumerable<MediaTrack> Listed(string type)
    {
        long count = _mpv.GetPropertyLong("track-list/count") ?? 0;
        for (long i = 0; i < count; i++)
            if (_mpv.GetPropertyString($"track-list/{i}/type") == type)
                yield return new(_mpv.GetPropertyLong($"track-list/{i}/id") ?? 0, _mpv.GetPropertyString($"track-list/{i}/lang"),
                    _mpv.GetPropertyBool($"track-list/{i}/default") ?? false, _mpv.GetPropertyBool($"track-list/{i}/external") ?? false,
                    _mpv.GetPropertyString($"track-list/{i}/external-filename"));
    }

    private IEnumerable<(string Type, long Number, string? File)> Entries(string type) => All().Where(track => track.Type == type);

    private List<string> Tracks() =>
        [.. All().Select(track => $"{track.Type} {track.Number} {Path.GetFileName(track.File)}".TrimEnd())];

    private int Number(string file) => (int)Entries("sub").Last(track => Path.GetFileName(track.File) == file).Number;
}
