namespace OkPlayer.Core.Tests.Ffi;

public sealed class TestFolderTests : IDisposable
{
    private readonly string _folder = Directory.CreateTempSubdirectory("okp-folder-").FullName;
    private readonly string _inner;

    public TestFolderTests()
    {
        _inner = Directory.CreateDirectory(Path.Combine(_folder, "inner")).FullName;
        File.WriteAllText(Path.Combine(_inner, "file"), "text");
    }

    public void Dispose()
    {
        if (Directory.Exists(_folder))
            Directory.Delete(_folder, recursive: true);
    }

    /// <summary>Nobody can delete what is in the inner folder until the returned action is called.</summary>
    private Action Hold()
    {
        if (OperatingSystem.IsWindows())
            return new FileStream(Path.Combine(_inner, "file"), FileMode.Open, FileAccess.Read, FileShare.Read).Dispose;
        var before = File.GetUnixFileMode(_inner);
        File.SetUnixFileMode(_inner, UnixFileMode.UserRead | UnixFileMode.UserExecute);
        return () =>
        {
            if (!OperatingSystem.IsWindows()) // the compiler does not see that this is known here
                File.SetUnixFileMode(_inner, before);
        };
    }

    [Fact]
    public void A_file_that_is_let_go_soon_is_waited_for()
    {
        var release = Hold();
        var other = new Thread(() => // not of the pool, which other tests may keep busy
        {
            Thread.Sleep(300);
            release();
        });
        other.Start();
        try { TestFolder.Delete(_folder); }
        finally { other.Join(); }
        Assert.False(Directory.Exists(_folder));
    }

    [Fact]
    public void A_file_that_is_never_let_go_is_told()
    {
        if (!OperatingSystem.IsWindows() && Environment.UserName == "root")
            return; // nothing is refused to that one
        var release = Hold();
        try
        {
            var error = Record.Exception(() => TestFolder.Delete(_folder, TimeSpan.FromMilliseconds(100)));
            Assert.True(error is IOException or UnauthorizedAccessException, $"{error}");
        }
        finally { release(); }
    }

    [Fact]
    public void A_folder_that_is_gone_already_is_no_mistake()
    {
        Directory.Delete(_folder, recursive: true);
        TestFolder.Delete(_folder);
    }
}
