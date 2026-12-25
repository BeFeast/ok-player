using System.Collections.Concurrent;
using OkPlayer.Core;
using OkPlayer.Mpv;
using Xunit.Abstractions;

namespace OkPlayer.IntegrationTests;

/// <summary>The same film is loaded once more, and the player gives it back the subtitle files of the viewer and the numbers of
/// the chosen tracks (<see cref="FilmLook"/>, <see cref="AddedSubtitles"/>). That is right only when libmpv gives every track the
/// number it had. A copy of libmpv in a test cannot say so; this asks the real one, by the commands of the player.</summary>
[Trait("Category", "Integration")]
public sealed class TracksAfterReloadTests : IDisposable
{
    private const ulong SubtitleReply = 77;
    private static readonly TimeSpan Soon = TimeSpan.FromSeconds(15);

    private readonly ITestOutputHelper _out;
    private readonly string _folder = Directory.CreateTempSubdirectory("okp-tracks-").FullName;
    private readonly MpvContext _mpv = new();
    private readonly BlockingCollection<bool> _loaded = new(), _answers = new();
    private readonly string _film;

    public TracksAfterReloadTests(ITestOutputHelper output)
    {
        _out = output;
        // The film has a track of its own, and a file beside it that libmpv finds by itself.
        string fixtures = Path.Combine(AppContext.BaseDirectory, "fixtures");
        _film = Path.Combine(_folder, "film.mkv");
        File.Copy(Path.Combine(fixtures, "subtest_text.mkv"), _film);
        File.Copy(Path.Combine(fixtures, "subtest.srt"), Path.Combine(_folder, "film.srt"));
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
        Load(null);
        int own = Tracks().Count;
        foreach (string file in files)
            Assert.True(Add(file, "select")); // as the viewer does
        List<string> before = Tracks();
        // The first and the last that came with the files. The film and libmpv would not choose them by themselves.
        int first = Number(files[0]), last = Number(files[^1]);
        Assert.NotEqual(first, last);
        Assert.True(before.Count > own);
        var look = new FilmLook { Subtitle = last, SecondSubtitle = first, SubtitleFiles = files };
        Choose(look.SubtitleTracks);
        Assert.Equal((last.ToString(), first.ToString()), Chosen());

        Load(look);
        foreach (string file in look.SubtitleFiles)
            Assert.True(Add(file, "auto"));
        Choose(look.SubtitleTracks);

        _out.WriteLine("before: " + string.Join(" | ", before));
        _out.WriteLine("after:  " + string.Join(" | ", Tracks()));
        Assert.Equal(before, Tracks());
        Assert.Equal((last.ToString(), first.ToString()), Chosen());
    }

    /// <param name="look">What is set while it loads, as the player does.</param>
    private void Load(FilmLook? look)
    {
        _mpv.Loadfile(_film);
        foreach (var (name, value) in look?.Properties ?? [])
            _mpv.SetProperty(name, value);
        Assert.True(_loaded.TryTake(out _, Soon), "The film did not load.");
    }

    private bool Add(string file, string how)
    {
        _mpv.CommandAsync(SubtitleReply, "sub-add", Path.Combine(_folder, file), how);
        Assert.True(_answers.TryTake(out bool ok, Soon), "libmpv did not answer.");
        return ok;
    }

    private void Choose(IReadOnlyList<(string Name, string Value)> tracks)
    {
        foreach (var (name, value) in tracks)
            _mpv.Command("set", name, value);
    }

    private (string?, string?) Chosen() => (_mpv.GetPropertyString("sid"), _mpv.GetPropertyString("secondary-sid"));

    private List<string> Tracks()
    {
        var all = new List<string>();
        long count = _mpv.GetPropertyLong("track-list/count") ?? 0;
        for (long i = 0; i < count; i++)
        {
            string? Of(string what) => _mpv.GetPropertyString($"track-list/{i}/{what}");
            all.Add($"{Of("type")} {Of("id")} {Path.GetFileName(Of("external-filename"))}".TrimEnd());
        }
        return all;
    }

    private int Number(string file)
    {
        string end = " " + file;
        string track = Tracks().Last(track => track.StartsWith("sub ", StringComparison.Ordinal) && track.EndsWith(end, StringComparison.Ordinal));
        return int.Parse(track.Split(' ')[1]);
    }
}
