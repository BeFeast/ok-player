using System.Runtime.Versioning;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using OkPlayer.Core.Jellyfin;

namespace OkPlayer.Tests.Jellyfin;

public sealed class JellyfinSessionFileTests : IDisposable
{
    private static readonly JellyfinSavedSession Session = new(FakeJellyfin.Server, FakeJellyfin.Token);

    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"okplayer-jellyfin-{Guid.NewGuid():N}");
    private string FilePath => Path.Combine(_directory, JellyfinSessionFile.FileName);

    public void Dispose()
    {
        if (Directory.Exists(_directory))
            Directory.Delete(_directory, recursive: true);
    }

    /// <summary>Turns every byte around, and like DPAPI refuses what it did not make.</summary>
    private sealed class Flip : IDataProtector
    {
        public byte[] Protect(byte[] data) => [0xF1, .. data.Select(b => (byte)~b)];

        public byte[] Unprotect(byte[] data) => data is [0xF1, .. var rest]
            ? [.. rest.Select(b => (byte)~b)] : throw new CryptographicException();
    }

    private JellyfinSessionFile Open() => new(_directory, new Flip());

    [Fact]
    public void A_sign_in_is_kept_encrypted_until_it_is_forgotten()
    {
        Assert.Null(Open().Load());
        Assert.True(Open().Forget()); // nothing there, not even the directory

        Assert.True(Open().Save(Session));
        Assert.Equal(Session, Open().Load());
        string raw = Encoding.Latin1.GetString(File.ReadAllBytes(FilePath));
        Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, raw));
        Assert.Single(Directory.GetFiles(_directory)); // no staged copy left

        Assert.True(Open().Forget());
        Assert.Null(Open().Load());
        Assert.False(File.Exists(FilePath));
    }

    [Fact]
    public async Task A_file_in_use_for_a_moment_does_not_sign_the_viewer_out()
    {
        Assert.True(Open().Save(Session));
        var locked = new FileStream(FilePath, FileMode.Open, FileAccess.Read, FileShare.None);
        Task release = Task.Run(async () => { await Task.Delay(80); locked.Dispose(); });
        Assert.Equal(Session, Open().Load());
        await release;
    }

    [Fact]
    public void A_damaged_file_is_no_sign_in()
    {
        Directory.CreateDirectory(_directory);
        foreach (byte[] content in new byte[][]
        {
            [], [1, 2, 3], new Flip().Protect("{"u8.ToArray()), new Flip().Protect("null"u8.ToArray()),
            new Flip().Protect("""{"server":"https://a"}"""u8.ToArray()), new byte[100_000],
        })
        {
            File.WriteAllBytes(FilePath, content);
            Assert.Null(Open().Load());
        }
    }

    [Theory]
    [InlineData("http://media.example.org")]
    [InlineData("https://user:word@media.example.org")]
    [InlineData("https://media.example.org/?api_key=1")]
    [InlineData("media.example.org")]
    [InlineData("")]
    public void Only_a_plain_https_address_is_kept(string server)
    {
        Assert.False(Open().Save(Session with { Server = server }));
        Assert.False(File.Exists(FilePath));
    }

    [Fact]
    public void A_file_that_cannot_be_deleted_is_reported()
    {
        Directory.CreateDirectory(FilePath); // a directory in its place
        Assert.False(Open().Forget());
        Assert.False(Open().Save(Session));
        Assert.Null(Open().Load());
    }

    [UserDpapiFact]
    [SupportedOSPlatform("windows")]
    public void Windows_protects_the_file_for_this_user()
    {
        var file = new JellyfinSessionFile(_directory);
        Assert.True(file.Save(Session));
        Assert.Equal(Session, new JellyfinSessionFile(_directory).Load());

        byte[] raw = File.ReadAllBytes(FilePath);
        Assert.All(FakeJellyfin.Secrets, secret => Assert.DoesNotContain(secret, Encoding.Latin1.GetString(raw)));
        raw[^1] ^= 1;
        File.WriteAllBytes(FilePath, raw);
        Assert.Null(new JellyfinSessionFile(_directory).Load());
    }
}

/// <summary>Skipped where Windows holds no key for the user: other systems, and a network logon such as SSH with a
/// key, in which DPAPI answers "access denied" to every program.</summary>
internal sealed class UserDpapiFactAttribute : FactAttribute
{
    public UserDpapiFactAttribute()
    {
        if (!OperatingSystem.IsWindows())
            Skip = "DPAPI is part of Windows.";
        else if (WindowsIdentity.GetCurrent().Groups?.Contains(new SecurityIdentifier(WellKnownSidType.NetworkSid, null)) == true)
            Skip = "A network logon has no DPAPI key of the user.";
    }
}
