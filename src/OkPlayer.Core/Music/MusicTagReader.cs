using System;
using System.Buffers.Binary;
using System.IO;
using System.Linq;
using System.Text;

namespace OkPlayer.Core.Music;

/// <summary>What the tags of an audio file say. Null: not stated.</summary>
public sealed record MusicTags
{
    public static readonly MusicTags None = new();
    /// <summary>The file was not opened. Only the instance counts.</summary>
    internal static readonly MusicTags NotRead = new();

    public string? Title { get; init; }
    public string? Artist { get; init; }
    public string? AlbumArtist { get; init; }
    public string? Album { get; init; }
    public int? Number { get; init; }
    public int? Disc { get; init; }
    public int? Year { get; init; }
    /// <summary>Seconds, for formats whose header states it.</summary>
    public double? Duration { get; init; }
}

/// <summary>Reads the text tags of FLAC, Ogg (Vorbis, Opus), ID3 (MP3, AAC, WAV, AIFF), MP4 (AAC, ALAC) and WMA files.
/// The format is told by the content, not by the extension. Artwork is skipped, not loaded. Anything unknown, broken
/// or unreadable has no tags: the file still plays and is listed by its name.</summary>
public static class MusicTagReader
{
    private const int MaxText = 1 << 20;    // one tag block that holds text only
    private const int MaxOggPacket = 4 << 20; // a picture may be inside; what comes before it still counts

    public static MusicTags Read(string path)
    {
        try
        {
            using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            return Read(file);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or NotSupportedException
                                       or System.Security.SecurityException)
        {
            return MusicTags.None;
        }
    }

    internal static MusicTags Read(Stream file)
    {
        var tags = new Collected();
        try { Read(file, tags); }
        catch (Exception ex) when (ex is EndOfStreamException or ArgumentException or OverflowException or IndexOutOfRangeException)
        {
            // cut short or not what it claims to be: what was read so far counts
        }
        return tags.ToTags();
    }

    private static void Read(Stream file, Collected tags)
    {
        byte[] head = Bytes(file, 0, (int)Math.Min(16, file.Length));
        long start = 0;
        if (Is(head, 0, "ID3"))
        {
            start = Id3v2(file, 0, tags);
            head = Bytes(file, start, (int)Math.Clamp(file.Length - start, 0, 16));
        }
        if (Is(head, 0, "fLaC"))
            Flac(file, start + 4, tags);
        else if (Is(head, 0, "OggS"))
            Ogg(file, start, tags);
        else if (Is(head, 0, "RIFF") && Is(head, 8, "WAVE"))
            Chunks(file, start + 12, bigEndian: false, tags);
        else if (Is(head, 0, "FORM") && (Is(head, 8, "AIFF") || Is(head, 8, "AIFC")))
            Chunks(file, start + 12, bigEndian: true, tags);
        else if (Is(head, 4, "ftyp"))
            Mp4(file, 0, file.Length, 0, tags);
        else if (head.AsSpan().StartsWith(AsfHeader))
            Asf(file, tags);
        else if (file.Length >= 128)
            Id3v1(Bytes(file, file.Length - 128, 128), tags);
    }

    // ---- FLAC and Ogg: Vorbis comments ----

    private static void Flac(Stream file, long at, Collected tags)
    {
        for (bool last = false; !last;)
        {
            byte[] head = Bytes(file, at, 4);
            last = (head[0] & 0x80) != 0;
            int type = head[0] & 0x7F, size = head[1] << 16 | head[2] << 8 | head[3];
            if (type == 0 && size >= 18)
            {
                byte[] info = Bytes(file, at + 4, 18);
                int rate = info[10] << 12 | info[11] << 4 | info[12] >> 4;
                long samples = (long)(info[13] & 0x0F) << 32 | BinaryPrimitives.ReadUInt32BigEndian(info.AsSpan(14));
                if (rate > 0 && samples > 0)
                    tags.Duration = (double)samples / rate;
            }
            else if (type == 4)
            {
                VorbisComments(Bytes(file, at + 4, Math.Min(size, MaxOggPacket)), 0, tags);
                return;
            }
            at += 4 + size;
        }
    }

    private static void Ogg(Stream file, long at, Collected tags)
    {
        // The second packet of the first stream is the comment. Packets are cut into segments of up to 255 bytes; a
        // shorter one ends the packet.
        var packet = new MemoryStream();
        int packets = 0;
        bool flac = false;
        uint? serial = null;
        while (packets < 2 && packet.Length < MaxOggPacket)
        {
            byte[] page = Bytes(file, at, 27);
            if (!Is(page, 0, "OggS"))
                break;
            byte[] segments = Bytes(file, at + 27, page[26]);
            long body = at + 27 + segments.Length;
            flac |= serial is null && Is(Bytes(file, body, (int)Math.Min(5, file.Length - body)), 1, "FLAC");
            uint stream = BinaryPrimitives.ReadUInt32LittleEndian(page.AsSpan(14));
            serial ??= stream;
            at = body + segments.Sum(size => size);
            if (stream != serial)
                continue;
            foreach (byte size in segments)
            {
                if (packets == 1)
                    packet.Write(Bytes(file, body, size));
                body += size;
                if (size < 255 && ++packets == 2)
                    break;
            }
        }
        byte[] comment = packet.ToArray();
        if (Is(comment, 0, "OpusTags"))
            VorbisComments(comment, 8, tags);
        else if (Is(comment, 1, "vorbis"))
            VorbisComments(comment, 7, tags);
        else if (flac)
            VorbisComments(comment, 4, tags);
        else
            VorbisComments(comment, 0, tags); // Speex
    }

    private static void VorbisComments(byte[] data, int at, Collected tags)
    {
        at = checked(at + 4 + Length(at));
        int count = Length(at);
        at += 4;
        for (int i = 0; i < count; i++)
        {
            int size = Length(at);
            int split = Array.IndexOf(data, (byte)'=', at + 4, Math.Min(size, 64));
            if (split > 0)
                tags.Set(Encoding.ASCII.GetString(data, at + 4, split - at - 4).ToUpperInvariant() switch
                {
                    "TITLE" => Field.Title,
                    "ARTIST" => Field.Artist,
                    "ALBUMARTIST" or "ALBUM ARTIST" => Field.AlbumArtist,
                    "ALBUM" => Field.Album,
                    "TRACKNUMBER" => Field.Number,
                    "DISCNUMBER" => Field.Disc,
                    "DATE" or "YEAR" => Field.Year,
                    _ => null,
                }, Encoding.UTF8, data.AsSpan(split + 1, at + 4 + size - split - 1));
            at += 4 + size;
        }

        // A length, checked to lie inside the block.
        int Length(int position)
        {
            uint size = BinaryPrimitives.ReadUInt32LittleEndian(data.AsSpan(position, 4));
            return size <= data.Length - position - 4 ? (int)size : throw new EndOfStreamException();
        }
    }

    // ---- ID3 ----

    /// <summary>Returns where the tag ends.</summary>
    private static long Id3v2(Stream file, long at, Collected tags)
    {
        byte[] head = Bytes(file, at, 10);
        int version = head[3], size = Syncsafe(head, 6);
        bool unsync = (head[5] & 0x80) != 0;
        long position = at + 10, end = Math.Min(position + size, file.Length);
        long after = at + 10 + size + ((head[5] & 0x10) != 0 ? 10 : 0);
        if (version is < 2 or > 4)
            return after;
        if (unsync && version < 4)
        {
            // Zeros were put in over the whole tag, sizes included.
            byte[] whole = Resync(Bytes(file, position, (int)Math.Min(end - position, MaxOggPacket)));
            Frames(new MemoryStream(whole), 0, whole.Length, version, (head[5] & 0x40) != 0, tags);
        }
        else
        {
            Frames(file, position, end, version, (head[5] & 0x40) != 0, tags);
        }
        return after;
    }

    private static void Frames(Stream file, long at, long end, int version, bool extended, Collected tags)
    {
        if (extended && version > 2)
        {
            byte[] size = Bytes(file, at, 4);
            at += version == 4 ? Syncsafe(size, 0) : 4L + BinaryPrimitives.ReadUInt32BigEndian(size);
        }
        int headSize = version == 2 ? 6 : 10;
        while (at + headSize < end)
        {
            byte[] head = Bytes(file, at, headSize);
            if (head[0] == 0)
                return; // padding
            long size = version switch
            {
                2 => head[3] << 16 | head[4] << 8 | head[5],
                3 => BinaryPrimitives.ReadUInt32BigEndian(head.AsSpan(4)),
                _ => Syncsafe(head, 4),
            };
            at += headSize;
            if (size > end - at)
                return;
            Field? field = Encoding.ASCII.GetString(head, 0, version == 2 ? 3 : 4) switch
            {
                "TIT2" or "TT2" => Field.Title,
                "TPE1" or "TP1" => Field.Artist,
                "TPE2" or "TP2" => Field.AlbumArtist,
                "TALB" or "TAL" => Field.Album,
                "TRCK" or "TRK" => Field.Number,
                "TPOS" or "TPA" => Field.Disc,
                "TDRC" or "TYER" or "TYE" => Field.Year,
                _ => null,
            };
            // The format flags: compressed and encrypted text is left alone.
            int flags = version == 2 ? 0 : head[9];
            bool plain = version == 4 ? (flags & 0x0C) == 0 : (flags & 0xC0) == 0;
            if (field is not null && plain && size is > 1 and <= MaxText)
            {
                byte[] text = Bytes(file, at, (int)size);
                if (version == 4 && (flags & 0x02) != 0)
                    text = Resync(text);
                int skip = version == 4 ? (flags & 0x40) >> 6 | (flags & 0x01) << 2 : (flags & 0x20) >> 5;
                Id3Text(field, text.AsSpan(Math.Min(skip, text.Length)), tags);
            }
            at += size;
        }
    }

    private static void Id3Text(Field? field, ReadOnlySpan<byte> data, Collected tags)
    {
        if (data.Length < 2)
            return;
        ReadOnlySpan<byte> text = data[1..];
        Encoding encoding = data[0] switch
        {
            1 when text.StartsWith((ReadOnlySpan<byte>)[0xFE, 0xFF]) => Encoding.BigEndianUnicode,
            1 => Encoding.Unicode,
            2 => Encoding.BigEndianUnicode,
            3 => Encoding.UTF8,
            _ => Encoding.Latin1,
        };
        tags.Set(field, encoding, text);
    }

    private static void Id3v1(byte[] data, Collected tags)
    {
        if (!Is(data, 0, "TAG"))
            return;
        tags.Set(Field.Title, Encoding.Latin1, data.AsSpan(3, 30));
        tags.Set(Field.Artist, Encoding.Latin1, data.AsSpan(33, 30));
        tags.Set(Field.Album, Encoding.Latin1, data.AsSpan(63, 30));
        tags.Set(Field.Year, Encoding.Latin1, data.AsSpan(93, 4));
        if (data[125] == 0 && data[126] != 0)
            tags.Set(Field.Number, data[126].ToString());
    }

    private static byte[] Resync(byte[] data)
    {
        var result = new byte[data.Length];
        int length = 0;
        for (int i = 0; i < data.Length; i++)
            if (data[i] != 0 || i == 0 || data[i - 1] != 0xFF)
                result[length++] = data[i];
        return result[..length];
    }

    private static int Syncsafe(byte[] data, int at) =>
        (data[at] & 0x7F) << 21 | (data[at + 1] & 0x7F) << 14 | (data[at + 2] & 0x7F) << 7 | data[at + 3] & 0x7F;

    // ---- WAV and AIFF chunks ----

    private static void Chunks(Stream file, long at, bool bigEndian, Collected tags)
    {
        uint byteRate = 0;
        while (at + 8 <= file.Length)
        {
            byte[] head = Bytes(file, at, 8);
            long size = bigEndian ? BinaryPrimitives.ReadUInt32BigEndian(head.AsSpan(4)) : BinaryPrimitives.ReadUInt32LittleEndian(head.AsSpan(4));
            long body = at + 8;
            if ((Is(head, 0, "id3 ") || Is(head, 0, "ID3 ")) && size > 10)
                Id3v2(file, body, tags);
            else if (Is(head, 0, "fmt ") && size >= 12)
                byteRate = BinaryPrimitives.ReadUInt32LittleEndian(Bytes(file, body, 12).AsSpan(8));
            else if (Is(head, 0, "data") && byteRate > 0)
                tags.Duration = (double)Math.Min(size, file.Length - body) / byteRate;
            else if (Is(head, 0, "LIST") && size is > 4 and <= MaxText)
                RiffInfo(Bytes(file, body, (int)size), tags);
            at = body + size + (size & 1);
        }
    }

    private static void RiffInfo(byte[] data, Collected tags)
    {
        if (!Is(data, 0, "INFO"))
            return;
        for (int at = 4; at + 8 <= data.Length;)
        {
            uint size = BinaryPrimitives.ReadUInt32LittleEndian(data.AsSpan(at + 4));
            if (size > data.Length - at - 8)
                return;
            tags.Set(Encoding.ASCII.GetString(data, at, 4) switch
            {
                "INAM" => Field.Title,
                "IART" => Field.Artist,
                "IPRD" => Field.Album,
                "ITRK" => Field.Number,
                "ICRD" => Field.Year,
                _ => null,
            }, Encoding.UTF8, data.AsSpan(at + 8, (int)size));
            at += 8 + (int)size + (int)(size & 1);
        }
    }

    // ---- MP4 ----

    private static void Mp4(Stream file, long at, long end, int level, Collected tags)
    {
        // moov / udta / meta / ilst / item / data
        string[] path = ["moov", "udta", "meta", "ilst"];
        while (at + 8 <= end)
        {
            byte[] head = Bytes(file, at, 8);
            long size = BinaryPrimitives.ReadUInt32BigEndian(head);
            int headSize = 8;
            if (size == 1)
            {
                size = BinaryPrimitives.ReadInt64BigEndian(Bytes(file, at + 8, 8));
                headSize = 16;
            }
            else if (size == 0)
            {
                size = end - at; // to the end
            }
            if (size < headSize || size > end - at)
                return;
            long body = at + headSize;
            if (level == 1 && Is(head, 4, "mvhd"))
                Mp4Duration(file, body, tags);
            else if (level == path.Length)
                Mp4Item(file, head, body, at + size, tags);
            else if (Is(head, 4, path[level]))
                Mp4(file, body + (level == 2 ? 4 : 0), at + size, level + 1, tags); // "meta" starts with a version
            at += size;
        }
    }

    private static void Mp4Duration(Stream file, long at, Collected tags)
    {
        bool wide = Bytes(file, at, 1)[0] == 1;
        byte[] data = Bytes(file, at + (wide ? 20 : 12), wide ? 12 : 8);
        uint scale = BinaryPrimitives.ReadUInt32BigEndian(data);
        ulong units = wide ? BinaryPrimitives.ReadUInt64BigEndian(data.AsSpan(4)) : BinaryPrimitives.ReadUInt32BigEndian(data.AsSpan(4));
        if (scale > 0 && units > 0 && units != (wide ? ulong.MaxValue : uint.MaxValue))
            tags.Duration = (double)units / scale;
    }

    private static void Mp4Item(Stream file, byte[] item, long at, long end, Collected tags)
    {
        Field? field = Encoding.Latin1.GetString(item, 4, 4) switch
        {
            "\u00A9nam" => Field.Title,
            "\u00A9ART" => Field.Artist,
            "aART" => Field.AlbumArtist,
            "\u00A9alb" => Field.Album,
            "\u00A9day" => Field.Year,
            "trkn" => Field.Number,
            "disk" => Field.Disc,
            _ => null,
        };
        if (field is null || end - at is < 16 or > MaxText)
            return;
        byte[] data = Bytes(file, at, (int)(end - at));
        uint size = BinaryPrimitives.ReadUInt32BigEndian(data);
        if (!Is(data, 4, "data") || size < 16 || size > data.Length)
            return;
        ReadOnlySpan<byte> value = data.AsSpan(16, (int)size - 16);
        if (field is not (Field.Number or Field.Disc))
            tags.Set(field, Encoding.UTF8, value);
        else if (value.Length >= 4)
            tags.Set(field, BinaryPrimitives.ReadUInt16BigEndian(value[2..]).ToString());
    }

    // ---- WMA ----

    private static readonly byte[] AsfHeader = new Guid("75B22630-668E-11CF-A6D9-00AA0062CE6C").ToByteArray();
    private static readonly byte[] AsfContent = new Guid("75B22633-668E-11CF-A6D9-00AA0062CE6C").ToByteArray();
    private static readonly byte[] AsfExtended = new Guid("D2D0A440-E307-11D2-97F0-00A0C95EA850").ToByteArray();

    private static void Asf(Stream file, Collected tags)
    {
        long end = Math.Min(file.Length, BinaryPrimitives.ReadInt64LittleEndian(Bytes(file, 16, 8)));
        for (long at = 30; at + 24 <= end;)
        {
            byte[] head = Bytes(file, at, 24);
            long size = BinaryPrimitives.ReadInt64LittleEndian(head.AsSpan(16));
            if (size < 24 || size > end - at)
                return;
            bool content = head.AsSpan().StartsWith(AsfContent), extended = head.AsSpan().StartsWith(AsfExtended);
            if ((content || extended) && size <= MaxOggPacket)
            {
                byte[] data = Bytes(file, at + 24, (int)size - 24);
                if (content)
                {
                    int title = U16(data, 0), author = U16(data, 2);
                    tags.Set(Field.Title, Encoding.Unicode, data.AsSpan(10, title));
                    tags.Set(Field.Artist, Encoding.Unicode, data.AsSpan(10 + title, author));
                }
                else
                {
                    AsfDescriptors(data, tags);
                }
            }
            at += size;
        }
    }

    private static void AsfDescriptors(byte[] data, Collected tags)
    {
        for (int i = 0, at = 2, count = U16(data, 0); i < count; i++)
        {
            int nameSize = U16(data, at);
            string name = Encoding.Unicode.GetString(data, at + 2, nameSize).TrimEnd('\0');
            at += 2 + nameSize;
            int type = U16(data, at), size = U16(data, at + 2);
            Field? field = name switch
            {
                "WM/AlbumArtist" => Field.AlbumArtist,
                "WM/AlbumTitle" => Field.Album,
                "WM/TrackNumber" => Field.Number,
                "WM/PartOfSet" => Field.Disc,
                "WM/Year" => Field.Year,
                _ => null,
            };
            ReadOnlySpan<byte> value = data.AsSpan(at + 4, size);
            if (type == 0)
                tags.Set(field, Encoding.Unicode, value);
            else if (type == 3 && size == 4) // a number
                tags.Set(field, BinaryPrimitives.ReadUInt32LittleEndian(value).ToString());
            at += 4 + size;
        }
    }

    // ---- helpers ----

    private static int U16(byte[] data, int at) => BinaryPrimitives.ReadUInt16LittleEndian(data.AsSpan(at, 2));

    private static byte[] Bytes(Stream file, long at, int count)
    {
        if (at < 0 || count < 0 || at > file.Length - count)
            throw new EndOfStreamException(); // before anything is allocated for a size that is a lie
        var data = new byte[count];
        file.Position = at;
        file.ReadExactly(data);
        return data;
    }

    private static bool Is(byte[] data, int at, string mark)
    {
        if (data.Length < at + mark.Length)
            return false;
        for (int i = 0; i < mark.Length; i++)
            if (data[at + i] != mark[i])
                return false;
        return true;
    }

    private enum Field { Title, Artist, AlbumArtist, Album, Number, Disc, Year }

    private sealed class Collected
    {
        private readonly string?[] _values = new string?[Enum.GetValues<Field>().Length];
        public double? Duration { get; set; }

        public void Set(Field? field, Encoding encoding, ReadOnlySpan<byte> text)
        {
            if (field is not null && text.Length <= MaxText)
                Set(field, encoding.GetString(text));
        }

        /// <summary>The first value that says something counts.</summary>
        public void Set(Field? field, string text)
        {
            if (field is not { } known || _values[(int)known] is not null)
                return;
            // Several values in one field are separated by a zero.
            string? first = text.TrimStart('\uFEFF').Split('\0').Select(part => part.Trim()).FirstOrDefault(part => part.Length > 0);
            if (first is { Length: <= 4096 })
                _values[(int)known] = string.Join(' ', first.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        }

        public MusicTags ToTags() => new()
        {
            Title = _values[(int)Field.Title],
            Artist = _values[(int)Field.Artist],
            AlbumArtist = _values[(int)Field.AlbumArtist],
            Album = _values[(int)Field.Album],
            Number = Number(Field.Number, 9999),
            Disc = Number(Field.Disc, 999),
            Year = Year(),
            Duration = Duration,
        };

        /// <summary>"3", "03" and "3/12" are 3.</summary>
        private int? Number(Field field, int max) =>
            int.TryParse(_values[(int)field]?.Split('/')[0], out int value) && value > 0 && value <= max ? value : null;

        /// <summary>The year a date starts with.</summary>
        private int? Year() =>
            _values[(int)Field.Year] is { Length: >= 4 } date && int.TryParse(date.AsSpan(0, 4), out int year) && year > 0 ? year : null;
    }
}
