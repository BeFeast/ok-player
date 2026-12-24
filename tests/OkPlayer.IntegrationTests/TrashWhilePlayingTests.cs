using OkPlayer.App.Services;
using OkPlayer.Core;
using OkPlayer.Mpv;

namespace OkPlayer.IntegrationTests;

/// <summary>"Move to Trash" for a film that libmpv plays: Windows moves it to the Recycle Bin while it plays, so nothing
/// is closed before that has worked. Leaves a copy of the fixture in the Recycle Bin.</summary>
[Trait("Category", "Integration")]
public class TrashWhilePlayingTests
{
    [Fact]
    public async Task APlayingFilm_GoesToTheBinFirst_AndIsClosedAfterwards()
    {
        string folder = Directory.CreateTempSubdirectory("okplayer-trash-").FullName;
        string film = Path.Combine(folder, "film.mkv"), subtitles = Path.Combine(folder, "film.srt");
        File.Copy(Path.Combine(AppContext.BaseDirectory, "fixtures", "subtest_text.mkv"), film);
        File.WriteAllText(subtitles, string.Empty);
        var failures = new List<Exception>();
        try
        {
            using var player = new MpvContext();
            player.SetOption("vo", "null");
            player.SetOption("ao", "null");
            player.Initialize();
            player.Command("loadfile", film, "replace");
            Assert.True(await Until(() => player.GetPropertyDouble("time-pos") > 0.1), "libmpv did not play the fixture");

            var bin = new RecycleBin(failures.Add);
            TrashFacts facts = bin.Look(film);
            Assert.False(facts.InUse);
            Assert.Null(HistoryTrash.ProblemOf(facts));

            bool goneWhenClosed = false, playedWhenClosed = false;
            var trash = new HistoryTrash(bin, _ => HistoryEditResult.Done, _ =>
            {
                goneWhenClosed = !File.Exists(film);
                playedWhenClosed = player.GetPropertyDouble("time-pos") is not null;
                player.Command("stop");
                return () => throw new InvalidOperationException("nothing is to be brought back");
            }, log: failures.Add);

            TrashOutcome outcome = await trash.MoveAsync(film, () => Task.FromResult(true));

            Assert.True(outcome == new TrashOutcome(TrashEnd.Moved, Closed: true, Forgotten: true),
                $"{outcome} {string.Join("; ", failures)}");
            Assert.True(goneWhenClosed, "it was closed before it was in the Recycle Bin");
            Assert.True(playedWhenClosed);
            Assert.False(File.Exists(film));
            Assert.True(File.Exists(subtitles));
        }
        finally { Directory.Delete(folder, recursive: true); }
    }

    private static async Task<bool> Until(Func<bool> done)
    {
        for (int i = 0; i < 200; i++)
        {
            if (done())
                return true;
            await Task.Delay(50);
        }
        return false;
    }
}
