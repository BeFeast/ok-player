using System.Text;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// Text for the C ABI: NUL-terminated UTF-8. Text that cannot cross unchanged is refused. The default
/// encoder would turn a lone surrogate, which Windows file names may contain, into U+FFFD, and an
/// embedded NUL would cut the string short; either way the core would act on a different file.
/// </summary>
internal static class Utf8Text
{
    private static readonly UTF8Encoding Strict = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);

    public static byte[] Encode(string text, string parameter)
    {
        ArgumentNullException.ThrowIfNull(text, parameter);
        if (text.Contains('\0'))
            throw new ArgumentException("The text contains a NUL character.", parameter);
        try
        {
            var bytes = new byte[Strict.GetByteCount(text) + 1];
            Strict.GetBytes(text, bytes);
            return bytes;
        }
        catch (EncoderFallbackException e)
        {
            throw new ArgumentException("The text is not valid Unicode.", parameter, e);
        }
    }

    /// <summary><see cref="Encode"/> for a directory the core keeps files in. A relative one would depend on
    /// the working directory.</summary>
    public static byte[] EncodeAbsolutePath(string path, string parameter)
    {
        var text = Encode(path, parameter);
        return Path.IsPathFullyQualified(path) ? text
            : throw new ArgumentException("The path is not absolute.", parameter);
    }

    /// <exception cref="EncoderFallbackException">The text has a lone surrogate.</exception>
    public static void RequireUnicode(string text) => Strict.GetByteCount(text);

    public static string Decode(ReadOnlySpan<byte> bytes)
    {
        try
        {
            return Strict.GetString(bytes);
        }
        catch (DecoderFallbackException e)
        {
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned text that is not UTF-8.", e);
        }
    }
}
