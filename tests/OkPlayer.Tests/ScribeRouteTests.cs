using System.Net;
using System.Net.Sockets;
using OkPlayer.Core;

namespace OkPlayer.Tests;

public sealed class ScribeRouteTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"okplayer-scribe-{Guid.NewGuid():N}");

    public void Dispose()
    {
        if (Directory.Exists(_directory))
            Directory.Delete(_directory, recursive: true);
    }

    [Theory]
    [InlineData("scribe.example.org", "https://scribe.example.org")]
    [InlineData(" https://scribe.example.org/ ", "https://scribe.example.org")]
    [InlineData("https://scribe.example.org/#/transcript/41", "https://scribe.example.org")]
    [InlineData("scribe.example.org:8443", "https://scribe.example.org:8443")]
    [InlineData("http://scribe.example.org", "http://scribe.example.org")] // never upgraded
    [InlineData("", "")]
    public void ServerOrigin_NamesTheHttpsOrigin(string typed, string expected)
        => Assert.Equal(expected, ScribeRoute.ServerOrigin(typed));

    [Fact]
    public void Save_ThenLoad_KeepsTheServerAndAddress()
    {
        Assert.Null(ScribeRoute.Load(_directory));
        var route = new ScribeRoute("https://scribe.example.org", "192.168.7.20");
        route.Save(_directory);
        Assert.Equal(route, ScribeRoute.Load(_directory));

        var next = new ScribeRoute("https://other.example.org");
        next.Save(_directory);
        Assert.Equal(next, ScribeRoute.Load(_directory));
        Assert.Equal([ScribeRoute.FileName], Directory.GetFiles(_directory).Select(Path.GetFileName));
    }

    [Fact]
    public void File_IsTheOneTheLinuxShellReads()
    {
        new ScribeRoute("https://scribe.example.org", "192.168.7.20").Save(_directory);
        Assert.Equal("""{"server":"https://scribe.example.org","ip":"192.168.7.20"}""",
            File.ReadAllText(Path.Combine(_directory, "scribe-lan.json")));

        File.WriteAllText(Path.Combine(_directory, "scribe-lan.json"), """{"server":"https://scribe.example.org"}""");
        Assert.Equal(new ScribeRoute("https://scribe.example.org"), ScribeRoute.Load(_directory));
    }

    [Theory]
    [InlineData("""{"server":"http://scribe.example.org","ip":""}""")]
    [InlineData("""{"server":"https://scribe.example.org/path","ip":""}""")]
    [InlineData("""{"ip":"192.168.7.20"}""")]
    [InlineData("not json")]
    [InlineData("null")]
    public void Load_IgnoresUnusableFiles(string contents)
    {
        Directory.CreateDirectory(_directory);
        File.WriteAllText(Path.Combine(_directory, ScribeRoute.FileName), contents);
        Assert.Null(ScribeRoute.Load(_directory));
    }

    [Fact]
    public void Load_IgnoresAnOversizedFile()
    {
        new ScribeRoute("https://scribe.example.org", new string('1', 4096)).Save(_directory);
        Assert.Null(ScribeRoute.Load(_directory));
    }

    [Fact]
    public void Forget_RemovesTheServer()
    {
        ScribeRoute.Forget(_directory); // nothing there yet
        new ScribeRoute("https://scribe.example.org").Save(_directory);
        ScribeRoute.Forget(_directory);
        Assert.Null(ScribeRoute.Load(_directory));
    }

    [Theory]
    [InlineData("10.1.2.3", true)]
    [InlineData("172.16.0.1", true)]
    [InlineData("172.31.255.1", true)]
    [InlineData("172.32.0.1", false)]
    [InlineData("192.168.3.4", true)]
    [InlineData("192.169.3.4", false)]
    [InlineData("127.0.0.1", false)]
    [InlineData("169.254.1.2", false)]
    [InlineData("203.0.113.2", false)]
    [InlineData("::1", false)]
    public void IsPrivate_IsRfc1918Only(string address, bool expected)
        => Assert.Equal(expected, ScribeRoute.IsPrivate(IPAddress.Parse(address)));

    [Fact]
    public async Task TrustedIp_UsesTheResolvedPrivateAddress()
    {
        var route = new ScribeRoute("https://scribe.example.org:8443", "192.168.7.20");
        string? asked = null;
        IPAddress? ip = await route.TrustedIpAsync(default, (host, _) =>
        {
            asked = host;
            return Task.FromResult(new[] { IPAddress.Parse("203.0.113.9"), IPAddress.Parse("10.1.2.3") });
        });
        Assert.Equal("scribe.example.org", asked);
        Assert.Equal(IPAddress.Parse("10.1.2.3"), ip);
    }

    [Fact]
    public async Task TrustedIp_FallsBackToTheSavedAddressOnlyWhenTheNameDoesNotResolve()
    {
        var route = new ScribeRoute("https://scribe.example.org", "192.168.7.20");
        Task<IPAddress[]> Fails(string host, CancellationToken ct) => throw new SocketException();
        Assert.Equal(IPAddress.Parse("192.168.7.20"), await route.TrustedIpAsync(default, Fails));
        Assert.Null(await (route with { Ip = "203.0.113.9" }).TrustedIpAsync(default, Fails));

        // The server is public now: the old private address must not stand in.
        Assert.Null(await route.TrustedIpAsync(default,
            (_, _) => Task.FromResult(new[] { IPAddress.Parse("203.0.113.9") })));
        Assert.Null(await new ScribeRoute("https://127.0.0.1", "192.168.7.20").TrustedIpAsync());
    }
}
