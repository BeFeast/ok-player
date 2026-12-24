using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

public sealed class ExternalLinkTests
{
    [Theory]
    [InlineData("https://www.youtube.com/watch?v=aqz-KE-bpKQ")]
    [InlineData("HTTPS://www.imdb.com/title/tt0000001")]
    public void An_https_page_opens_on_request(string address)
    {
        Assert.True(ExternalLink.TryCreate("Trailer", address, out var link));
        var opened = new List<string>();
        Assert.True(link.Open(privateSession: false, opened.Add));
        Assert.Equal([new Uri(address).AbsoluteUri], opened);
        Assert.StartsWith("https://", opened[0]);
    }

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("http://www.youtube.com/watch?v=aqz-KE-bpKQ")]
    [InlineData("javascript:alert(1)")]
    [InlineData("file:///C:/Windows/System32/calc.exe")]
    [InlineData(@"C:\Windows\System32\calc.exe")]
    [InlineData(@"\\host\share\run.exe")]
    [InlineData("ms-settings:")]
    [InlineData("calc.exe")]
    [InlineData("//www.youtube.com/watch")]
    [InlineData("https:www.youtube.com")]
    [InlineData("https://")]
    [InlineData("https:///watch")]
    [InlineData("https://www.youtube.com@evil.example/")]
    [InlineData("https://user:word@example.org/")]
    [InlineData(" https://example.org/")]
    [InlineData("https://example.org/a b")]
    [InlineData("https://example.org/\r\nX: y")]
    [InlineData("https://example.org\\@evil.example/")]
    [InlineData("https://example.org/\" --flag")]
    public void Anything_else_is_not_a_link(string? address)
    {
        Assert.False(ExternalLink.TryCreate("Trailer", address, out var link));
        Assert.Null(link);
    }

    [Fact]
    public void An_overlong_address_is_not_a_link() =>
        Assert.False(ExternalLink.TryCreate("Trailer", "https://example.org/" + new string('a', 2048), out _));

    [Fact]
    public void A_private_session_opens_nothing()
    {
        Assert.True(ExternalLink.TryCreate("Trailer", "https://example.org/", out var link));
        Assert.False(link.Open(privateSession: true, _ => Assert.Fail("opened")));
    }

    [Fact]
    public void A_link_without_a_name_shows_its_host()
    {
        Assert.True(ExternalLink.TryCreate(" ", "https://example.org/a", out var link));
        Assert.Equal("example.org", link.Name);
    }
}
