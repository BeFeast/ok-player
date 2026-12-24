using OkPlayer.App.Services;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>The Recycle Bin of Windows: the answers the shell gets, and on Windows real files. A run on Windows leaves a
/// few empty files in the Recycle Bin.</summary>
public sealed class RecycleBinTests : IDisposable
{
    private const uint Recycles = 0x80; // TSF_DELETE_RECYCLE_IF_POSSIBLE
    private const int Abort = unchecked((int)0x80004004);

    private readonly TempFolder _disk = new();
    private readonly List<Exception> _failures = new();

    public void Dispose() => _disk.Dispose();

    private RecycleBin Bin => new(_failures.Add);

    private RecycleBin.Sink Sink(Func<bool> mayGo) => new(mayGo, _failures.Add);

    [Theory]
    [InlineData(0xA000000Cu, true)]  // a symbolic link
    [InlineData(0xA0000003u, true)]  // a mounted folder
    [InlineData(0xA000001Du, true)]  // a link made by Linux on Windows
    [InlineData(0x9000001Au, false)] // kept by OneDrive
    [InlineData(0x9000601Au, false)]
    [InlineData(0x80000013u, false)] // deduplicated
    public void ATagThatStandsForAnotherName_IsALink(uint tag, bool link) =>
        Assert.Equal(link, RecycleBin.LeadsElsewhere(tag));

    [Fact]
    public void AFileThatWindowsWouldDeleteForGood_IsStoppedBeforeItIsDeleted()
    {
        Assert.Equal(Abort, Sink(() => true).PreDeleteItem(~Recycles, 0));
        Assert.Equal(0, Sink(() => true).PreDeleteItem(Recycles, 0));
        Assert.Equal(Abort, Sink(() => false).PreDeleteItem(Recycles, 0)); // too big: the flag is set all the same
        Assert.Equal(Abort, Sink(() => throw new IOException()).PreDeleteItem(Recycles, 0));
        Assert.Single(_failures);
    }

    [Theory]
    [InlineData(Recycles, 0, 1, true)]
    [InlineData(Recycles, 0, 0, false)]     // deleted, but there is no place in the bin
    [InlineData(Recycles, Abort, 1, false)] // it failed
    [InlineData(0u, 0, 1, false)]
    public void OnlyAPlaceInTheBin_CountsAsMoved(uint flags, int result, int place, bool moved)
    {
        var sink = Sink(() => true);
        sink.PreDeleteItem(flags, 0);
        sink.PostDeleteItem(flags, 0, result, place);
        Assert.Equal(moved, sink.InBin);
    }

    [WindowsFact]
    public void ARealFile_GoesToTheBin_AndTheSubtitlesBesideItStay()
    {
        _disk.Touch("film.mkv", "film.srt", "film.en.srt");
        TrashFacts facts = Bin.Look(_disk["film.mkv"]);
        Assert.Equal((true, false, false, false), (facts.Exists, facts.IsLink, facts.InUse, facts.AccessDenied));

        RecycleResult result = Bin.Recycle(_disk["film.mkv"]);

        Assert.True(result == RecycleResult.InBin, $"{result} {string.Join("; ", _failures)}");
        Assert.False(File.Exists(_disk["film.mkv"]));
        Assert.True(File.Exists(_disk["film.srt"]) && File.Exists(_disk["film.en.srt"]));
    }

    [WindowsFact]
    public void AFileInUse_IsSeen_AndStays()
    {
        _disk.Touch("film.mkv");
        using (new FileStream(_disk["film.mkv"], FileMode.Open, FileAccess.Read, FileShare.ReadWrite)) // as the engine does
        {
            Assert.True(Bin.Look(_disk["film.mkv"]).InUse);
            Assert.Equal(RecycleResult.NotMoved, Bin.Recycle(_disk["film.mkv"]));
        }
        Assert.True(File.Exists(_disk["film.mkv"]));
        Assert.False(Bin.Look(_disk["film.mkv"]).InUse);
    }

    [WindowsFact]
    public void AnotherFileInItsPlace_Stays()
    {
        _disk.Touch("film.mkv", "new.mkv");
        FileIdentity? asked = Bin.Look(_disk["film.mkv"]).File;
        Assert.NotNull(asked);
        Assert.Equal(asked, Bin.Look(_disk["film.mkv"]).File);
        File.Move(_disk["film.mkv"], _disk["old.mkv"]);
        File.Move(_disk["new.mkv"], _disk["film.mkv"]);

        Assert.Equal(RecycleResult.NotMoved, Bin.Recycle(_disk["film.mkv"], asked));
        Assert.True(File.Exists(_disk["film.mkv"]));
    }

    [WindowsFact]
    public void AFolderInItsPlace_Stays_AndAFileThatIsGoneIsNotCalledUnmoved()
    {
        _disk.Touch("film.mkv");
        FileIdentity? asked = Bin.Look(_disk["film.mkv"]).File;
        File.Delete(_disk["film.mkv"]);
        Assert.Equal(RecycleResult.Gone, Bin.Recycle(_disk["film.mkv"], asked));

        _disk.Touch("film.mkv/inside.txt");
        Assert.Equal(RecycleResult.Gone, Bin.Recycle(_disk["film.mkv"], asked));
        Assert.Equal(RecycleResult.Gone, Bin.Recycle(_disk["film.mkv"]));
        Assert.True(File.Exists(_disk["film.mkv/inside.txt"]));
    }

    [WindowsFact]
    public void AFileWithADotAtTheEnd_IsNotTakenForTheOneWithout()
    {
        _disk.Touch("film.mkv");
        string dotted = @"\\?\" + Path.GetFullPath(_disk["film.mkv"]) + ".";
        File.WriteAllText(dotted, string.Empty);
        try
        {
            Assert.Equal(RecycleResult.NotMoved, Bin.Recycle(dotted));
            Assert.True(File.Exists(_disk["film.mkv"]) && File.Exists(dotted));
        }
        finally { File.Delete(dotted); }
    }

    [WindowsFact]
    public void AMissingFile_AndAFolder_AreNotThere()
    {
        _disk.Touch("folder/film.mkv");
        Assert.False(Bin.Look(_disk["gone.mkv"]).Exists);
        Assert.False(Bin.Look(_disk["folder"]).Exists);
    }

    [SymbolicLinkFact]
    public void ALink_IsSeenAsOne()
    {
        if (!OperatingSystem.IsWindows())
            return;
        _disk.Touch("film.mkv");
        File.CreateSymbolicLink(_disk["link.mkv"], _disk["film.mkv"]);
        Assert.True(Bin.Look(_disk["link.mkv"]).IsLink);
        Assert.False(Bin.Look(_disk["film.mkv"]).IsLink);
    }
}
