using System.Text;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Shortcuts built byte by byte after [MS-SHLLINK]; the ones Windows makes are read in
/// <see cref="FolderLinksOnDiskTests"/>.</summary>
public class ShellLinkTests
{
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void ALocalFolder(bool idList)
    {
        var target = ShellLink.Parse(Build(LocalInfo(@"D:\Films", ""), folder: true, idList: idList), null);

        Assert.Equal(new ShellLink.Target(@"D:\Films", IsFolder: true), target);
    }

    [Fact]
    public void AVideo_WithThePathInTwoParts()
        => Assert.Equal(new ShellLink.Target(@"D:\Films\a.mkv", IsFolder: false),
            ShellLink.Parse(Build(LocalInfo(@"D:\", @"Films\a.mkv")), null));

    [Fact]
    public void TheUnicodePathWins()
        => Assert.Equal(@"D:\Фильмы 映画", ShellLink.Parse(Build(LocalInfo(@"D:\?????? ??", "", @"D:\Фильмы 映画")), null)?.Path);

    [Fact]
    public void AShareOnAServer()
        => Assert.Equal(@"\\nas\video\Films", ShellLink.Parse(Build(ShareInfo(@"\\nas\video", "Films"), folder: true), null)?.Path);

    [Fact]
    public void WithoutLinkInfo_TheRelativePathCounts()
    {
        string folder = Path.Combine(Path.GetTempPath(), "links");
        string up = ".." + Path.DirectorySeparatorChar + "Films";

        Assert.Equal(Path.Combine(Path.GetTempPath(), "Films"), ShellLink.Parse(Build(null, relative: up), folder)?.Path);
        Assert.Null(ShellLink.Parse(Build(null, relative: up), null));
    }

    [Fact]
    public void Variables_AreFilledInForALocalPath_ButNeverSentToAServer()
    {
        Environment.SetEnvironmentVariable("OKP_TEST_DIR", @"D:\Films");
        Environment.SetEnvironmentVariable("OKP_TEST_NET", @"\\nas\video");

        Assert.Equal(@"D:\Films\a", ShellLink.Parse(Build(null, variables: @"%OKP_TEST_DIR%\a"), null)?.Path);
        Assert.Equal(@"\\nas\%OKP_TEST_DIR%", ShellLink.Parse(Build(null, variables: @"\\nas\%OKP_TEST_DIR%"), null)?.Path);
        Assert.Null(ShellLink.Parse(Build(null, variables: @"%OKP_TEST_NET%\%OKP_TEST_DIR%"), null));
    }

    [Fact]
    public void WithoutAPath_ThereIsNoTarget() => Assert.Null(ShellLink.Parse(Build(null, idList: true), null));

    [Fact]
    public void DamagedShortcuts_NeverThrow()
    {
        byte[] whole = Build(ShareInfo(@"\\nas\video", "Films"), relative: "x", idList: true);
        for (int length = 0; length < whole.Length; length++)
            _ = ShellLink.Parse(whole.AsSpan(0, length), "x");
        for (int at = 0; at < whole.Length; at++)
            foreach (byte value in new byte[] { 0, 0x7F, 0xFF })
            {
                var damaged = (byte[])whole.Clone();
                damaged[at] = value;
                _ = ShellLink.Parse(damaged, "x");
            }
        whole[4] ^= 1; // another class id
        Assert.Null(ShellLink.Parse(whole, "x"));
    }

    internal static byte[] Build(byte[]? info, bool folder = false, bool idList = false, string? relative = null, string? variables = null)
    {
        var bytes = new MemoryStream();
        var writer = new BinaryWriter(bytes);
        writer.Write(0x4C);
        writer.Write(new Guid("00021401-0000-0000-C000-000000000046").ToByteArray());
        writer.Write((idList ? 1 : 0) | (info is null ? 0 : 2) | (relative is null ? 0 : 8) | 0x80);
        writer.Write(folder ? 0x10 : 0x20);
        writer.Write(new byte[0x4C - 0x1C]);
        if (idList)
        {
            writer.Write((ushort)6);
            writer.Write(new byte[] { 4, 0, 9, 9, 0, 0 });
        }
        writer.Write(info ?? []);
        if (relative is not null)
        {
            writer.Write((ushort)relative.Length);
            writer.Write(Encoding.Unicode.GetBytes(relative));
        }
        if (variables is not null)
        {
            var block = new byte[0x314];
            BitConverter.GetBytes(0x314).CopyTo(block, 0);
            BitConverter.GetBytes(0xA0000001).CopyTo(block, 4);
            Encoding.Unicode.GetBytes(variables).CopyTo(block, 8 + 260);
            writer.Write(block);
        }
        writer.Write(0);
        return bytes.ToArray();
    }

    private static byte[] Z(string text) => [.. Encoding.ASCII.GetBytes(text), 0];
    private static byte[] Wide(string text) => Encoding.Unicode.GetBytes(text + '\0');

    private static byte[] LocalInfo(string root, string suffix, string? unicodeRoot = null)
    {
        int header = unicodeRoot is null ? 0x1C : 0x24;
        byte[] a = Z(root), b = Z(suffix), c = unicodeRoot is null ? [] : Wide(unicodeRoot), d = unicodeRoot is null ? [] : Wide(suffix);
        int size = header + a.Length + b.Length + c.Length + d.Length;
        var fields = new List<int> { size, header, 1, 0, header, 0, header + a.Length };
        if (unicodeRoot is not null)
            fields.AddRange([header + a.Length + b.Length, header + a.Length + b.Length + c.Length]);
        return [.. fields.SelectMany(BitConverter.GetBytes), .. a, .. b, .. c, .. d];
    }

    internal static byte[] ShareInfo(string share, string suffix)
    {
        byte[] name = Z(share), rest = Z(suffix);
        int[] network = [0x14 + name.Length, 0, 0x14, 0, 0x20000];
        int[] info = [0x1C + network[0] + rest.Length, 0x1C, 2, 0, 0, 0x1C, 0x1C + network[0]];
        return [.. info.SelectMany(BitConverter.GetBytes), .. network.SelectMany(BitConverter.GetBytes), .. name, .. rest];
    }
}
