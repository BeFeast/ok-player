using System.Buffers.Binary;
using System.Text;
using OkPlayer.Core.Music;

namespace OkPlayer.Tests.Music;

public sealed class MusicTagReaderTests : MusicFiles
{
    private static readonly string[] Fields =
        ["title=Ночь", "ARTIST=Guest", "AlbumArtist=Night Harbour", "ALBUM=Evening Transit", "TRACKNUMBER=03/12", "DISCNUMBER=2", "DATE=2026-02-05"];

    private static MusicTags Read(byte[] file) => MusicTagReader.Read(new MemoryStream(file));

    private static readonly MusicTags Expected = new()
    {
        Title = "Ночь", Artist = "Guest", AlbumArtist = "Night Harbour", Album = "Evening Transit", Number = 3, Disc = 2, Year = 2026,
    };

    [Fact]
    public void Flac_comments() => Assert.Equal(Expected with { Duration = 2 }, Read(Flac(Fields)));

    // ---- Ogg ----

    private static byte[] Page(int serial, bool endsPacket, byte[] body)
    {
        var sizes = new List<byte>();
        for (int left = body.Length; left >= 255; left -= 255)
            sizes.Add(255);
        if (endsPacket)
            sizes.Add((byte)(body.Length % 255));
        return Join("OggS"u8.ToArray(), new byte[10], Little(serial), new byte[8], [(byte)sizes.Count], [.. sizes], body);
    }

    [Theory]
    [InlineData("OpusTags")]
    [InlineData("\u0003vorbis")]
    [InlineData("")] // Speex
    public void Ogg_with_a_comment_over_several_pages(string mark)
    {
        byte[] comment = Join(Encoding.Latin1.GetBytes(mark), VorbisComments([.. Fields, "NOTE=" + new string('x', 600)]));
        byte[] file = Join(
            Page(7, true, [1, 2, 3]), Page(9, true, [4]), // another stream between
            Page(7, false, comment[..510]), Page(7, true, comment[510..]), Page(7, true, new byte[100]));
        Assert.Equal(Expected, Read(file));
    }

    [Fact]
    public void Flac_in_ogg() =>
        Assert.Equal(Expected, Read(Join(Page(7, true, Join([0x7F], "FLAC"u8.ToArray(), new byte[46])),
            Page(7, true, Join([4, 0, 0, 0], VorbisComments(Fields))))));

    // ---- ID3 ----

    private static byte[] Syncsafe(int value) => [(byte)(value >> 21 & 127), (byte)(value >> 14 & 127), (byte)(value >> 7 & 127), (byte)(value & 127)];

    private static byte[] Id3(int version, byte flags, params (string Id, byte[] Text)[] frames)
    {
        byte[] body = Join(frames.Select(frame => version == 2
            ? Join(Encoding.ASCII.GetBytes(frame.Id), Big(frame.Text.Length)[1..], frame.Text)
            : Join(Encoding.ASCII.GetBytes(frame.Id), version == 4 ? Syncsafe(frame.Text.Length) : Big(frame.Text.Length), new byte[2], frame.Text)).ToArray());
        if ((flags & 0x80) != 0)
            body = body.SelectMany(value => value == 0xFF ? new byte[] { 0xFF, 0 } : [value]).ToArray();
        body = Join(body, new byte[20]); // padding
        return Join("ID3"u8.ToArray(), [(byte)version, 0, flags], Syncsafe(body.Length), body);
    }

    private static byte[] Text(byte encoding, string text) => Join([encoding], encoding switch
    {
        1 => Join([0xFF, 0xFE], Encoding.Unicode.GetBytes(text + "\0")),
        2 => Encoding.BigEndianUnicode.GetBytes(text),
        3 => Encoding.UTF8.GetBytes(text),
        _ => Encoding.Latin1.GetBytes(text),
    });

    [Theory]
    [InlineData(3, 0, 1)]
    [InlineData(3, 0x80, 1)]
    [InlineData(4, 0, 3)]
    [InlineData(4, 0, 2)]
    public void Id3_in_an_mp3(int version, byte flags, byte encoding)
    {
        // A picture larger than one size byte: sizes are written differently in 2.3 and 2.4.
        byte[] tag = Id3(version, flags, ("APIC", new byte[1000]), ("TIT2", Text(encoding, "Ночь")), ("TPE1", Text(0, "Guest")),
            ("TPE2", Text(0, "Night Harbour")), ("TALB", Text(0, "Evening Transit")), ("TRCK", Text(0, "03/12")), ("TPOS", Text(0, "2")),
            (version == 4 ? "TDRC" : "TYER", Text(0, "2026")));
        Assert.Equal(Expected, Read(Join(tag, [0xFF, 0xFB, 0x90, 0], new byte[400])));
    }

    [Fact]
    public void Old_id3_of_both_kinds()
    {
        Assert.Equal(new MusicTags { Title = "Caf\u00E9", Number = 4 },
            Read(Join(Id3(2, 0, ("TT2", Text(0, "Caf\u00E9")), ("TRK", Text(0, "4"))), new byte[200])));

        var last = new byte[128];
        "TAG"u8.CopyTo(last);
        "Alison Hell"u8.CopyTo(last.AsSpan(3));
        "Annihilator"u8.CopyTo(last.AsSpan(33));
        "Alice In Hell"u8.CopyTo(last.AsSpan(63));
        "1989"u8.CopyTo(last.AsSpan(93));
        last[126] = 2;
        Assert.Equal(new MusicTags { Title = "Alison Hell", Artist = "Annihilator", Album = "Alice In Hell", Year = 1989, Number = 2 },
            Read(Join(new byte[300], last)));
    }

    [Fact]
    public void Several_values_count_as_the_first() =>
        Assert.Equal("One", Read(Join(Id3(4, 0, ("TPE1", Text(3, "One\0Two"))), new byte[200])).Artist);

    // ---- WAV, AIFF ----

    [Fact]
    public void Wav_with_info_and_length()
    {
        byte[] Chunk(string id, byte[] data) => Join(Encoding.ASCII.GetBytes(id), Little(data.Length), data, new byte[data.Length & 1]);
        byte[] format = Join([1, 0, 1, 0], Little(8000), Little(8000), [1, 0, 8, 0]);
        byte[] body = Join("WAVE"u8.ToArray(), Chunk("fmt ", format), Chunk("data", new byte[24000]),
            Chunk("LIST", Join("INFO"u8.ToArray(), Chunk("INAM", "Odd"u8.ToArray()), Chunk("IART", "Guest\0"u8.ToArray()))));
        Assert.Equal(new MusicTags { Title = "Odd", Artist = "Guest", Duration = 3 }, Read(Join("RIFF"u8.ToArray(), Little(body.Length), body)));
    }

    [Fact]
    public void Aiff_with_id3()
    {
        byte[] tag = Id3(3, 0, ("TIT2", Text(1, "Ночь")));
        byte[] body = Join("AIFF"u8.ToArray(), "SSND"u8.ToArray(), Big(3), new byte[4], "ID3 "u8.ToArray(), Big(tag.Length), tag);
        Assert.Equal("Ночь", Read(Join("FORM"u8.ToArray(), Big(body.Length), body)).Title);
    }

    // ---- MP4, WMA ----

    private static byte[] Box(string id, params byte[][] body)
    {
        byte[] all = Join(body);
        return Join(Big(all.Length + 8), Encoding.Latin1.GetBytes(id), all);
    }

    private static byte[] Item(string id, byte[] value) => Box(id, Box("data", Big(1), Big(0), value));

    [Fact]
    public void Mp4_with_the_tags_after_the_sound()
    {
        byte[] list = Box("ilst", Item("\u00A9nam", Encoding.UTF8.GetBytes("Ночь")), Item("\u00A9ART", "Guest"u8.ToArray()),
            Item("aART", "Night Harbour"u8.ToArray()), Item("\u00A9alb", "Evening Transit"u8.ToArray()), Item("covr", new byte[5000]),
            Item("trkn", [0, 0, 0, 3, 0, 12, 0, 0]), Item("disk", [0, 0, 0, 2, 0, 2]), Item("\u00A9day", "2026-02-05"u8.ToArray()));
        byte[] file = Join(Box("ftyp", "M4A "u8.ToArray(), Big(0)), Box("mdat", new byte[3000]),
            Box("moov", Box("mvhd", Big(0), Big(0), Big(0), Big(1000), Big(61500)), Box("udta", Box("meta", Big(0), Box("hdlr", new byte[25]), list))));
        Assert.Equal(Expected with { Duration = 61.5 }, Read(file));
    }

    [Fact]
    public void Wma()
    {
        byte[] Wide(string text) => Encoding.Unicode.GetBytes(text + "\0");
        byte[] Short(int value) => Little(value)[..2];
        byte[] Object(string id, byte[] body) => Join(new Guid(id).ToByteArray(), Little(body.Length + 24), Little(0), body);
        byte[] Value(string name, int type, byte[] value) => Join(Short(Wide(name).Length), Wide(name), Short(type), Short(value.Length), value);
        byte[] content = Object("75B22633-668E-11CF-A6D9-00AA0062CE6C",
            Join(Short(Wide("Ночь").Length), Short(Wide("Guest").Length), new byte[6], Wide("Ночь"), Wide("Guest")));
        byte[] extended = Object("D2D0A440-E307-11D2-97F0-00A0C95EA850", Join(Short(5), Value("WM/AlbumTitle", 0, Wide("Evening Transit")),
            Value("WM/AlbumArtist", 0, Wide("Night Harbour")), Value("WM/TrackNumber", 3, Little(3)), Value("WM/PartOfSet", 0, Wide("2/2")),
            Value("WM/Year", 0, Wide("2026"))));
        byte[] objects = Join(content, extended);
        byte[] file = Join(new Guid("75B22630-668E-11CF-A6D9-00AA0062CE6C").ToByteArray(), Little(objects.Length + 30), Little(0), new byte[6], objects, new byte[50]);
        Assert.Equal(Expected, Read(file));
    }

    // ---- damage ----

    [Fact]
    public void Sizes_that_are_lies_do_not_allocate_or_throw()
    {
        byte[] lie = Join("fLaC"u8.ToArray(), [0x84, 0xFF, 0xFF, 0xFF], [1]);
        long before = GC.GetAllocatedBytesForCurrentThread();
        Assert.Equal(MusicTags.None, Read(lie));
        Assert.InRange(GC.GetAllocatedBytesForCurrentThread() - before, 0, 1 << 20);
        Assert.Equal(MusicTags.None, Read(Join("ID3"u8.ToArray(), [3, 0, 0], [127, 127, 127, 127], "TIT2"u8.ToArray(), Big(-1), new byte[20])));
        Assert.Equal(new MusicTags { Duration = 2 }, Read(Flac("TITLE=Cut off")[..^3]));
        Assert.Equal(MusicTags.None, Read([]));
    }

    [Fact]
    public void Damaged_files_never_stop_a_scan()
    {
        byte[][] files =
        [
            Flac(Fields), Join(Id3(4, 0, ("TIT2", Text(3, "A"))), new byte[200]), Join(Id3(3, 0x80, ("TIT2", Text(1, "A"))), new byte[200]),
            Join(Page(1, true, [1]), Page(1, true, Join("OpusTags"u8.ToArray(), VorbisComments(Fields)))),
            Join(Box("ftyp", Big(0)), Box("moov", Box("udta", Box("meta", Big(0), Box("ilst", Item("\u00A9nam", [65])))))),
        ];
        var random = new Random(1521);
        foreach (byte[] file in files)
        {
            for (int length = 0; length < file.Length; length++)
                Read(file[..length]);
            for (int i = 0; i < 2000; i++)
            {
                byte[] damaged = [.. file];
                for (int n = random.Next(1, 5); n > 0; n--)
                    damaged[random.Next(damaged.Length)] = (byte)random.Next(256);
                Read(damaged);
            }
        }
    }

    [Fact]
    public void A_file_that_cannot_be_opened_has_no_tags() => Assert.Equal(MusicTags.None, MusicTagReader.Read(At("gone.flac")));
}
