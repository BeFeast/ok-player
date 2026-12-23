using OkPlayer.Core;

namespace OkPlayer.Tests;

public class FolderScanTests : IDisposable
{
    private readonly TempFolder _root = new();

    public void Dispose() => _root.Dispose();

    private static List<string> MediaFiles(string root, int maxDepth = FolderScan.DefaultMaxDepth)
        => new FolderScan { MaxDepth = maxDepth }.Run([root]).Media.Select(item => item.Path).ToList();

    [Fact]
    public void MediaFiles_CollectsRecursively_NaturalSorted_SkipsNonMedia()
    {
        _root.Touch("b.mkv", "a.mp4", "notes.txt", "sub/c10.mkv", "sub/c9.mkv", "sub/readme.nfo");

        Assert.Equal(
            new[] { "a.mp4", "b.mkv", "sub/c9.mkv", "sub/c10.mkv" }.Select(name => _root[name]),
            MediaFiles(_root.Path));
    }

    [Fact]
    public void MediaFiles_RespectsMaxDepth()
    {
        _root.Touch("top.mkv", "d1/deep.mkv", "d1/d2/tooDeep.mkv");

        // maxDepth 1: root files (depth 0) + one level down (depth 1). d1/d2 (depth 2) is not descended.
        Assert.Equal(new[] { _root["d1/deep.mkv"], _root["top.mkv"] }, MediaFiles(_root.Path, maxDepth: 1));
    }

    [Fact]
    public void MediaFiles_MissingRoot_ReturnsEmpty()
    {
        var result = new FolderScan().Run([_root["does-not-exist"]]);

        Assert.Empty(result.Media);
        Assert.Equal(new SkippedLink("does-not-exist", LinkProblem.Missing), Assert.Single(result.Skipped));
    }

    [Fact] // a child entry removed/locked mid-enumeration must not discard the siblings already seen
    public void KeepsEntriesListedBeforeAFault()
    {
        var files = new FakeFolderFiles();
        files.Folder("films", "a.mkv", "b.mkv").Fail("films", new IOException("entry vanished mid-enumeration"));
        files.Folder("films/later", "c.mkv");

        var result = files.Scan().Run([files["films"]]);

        Assert.Equal(new[] { "a.mkv", "b.mkv", "c.mkv" }, result.Media.Select(item => Path.GetFileName(item.Path)));
        Assert.False(result.Complete);
    }
}
