using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;

namespace OkPlayer.Core.Ffi;

/// <summary>JSON requests to the core and its JSON replies. A value that would change on the way is
/// refused, and a reply of another shape is an <see cref="OkpCoreException"/>.</summary>
internal static class CoreJson
{
    /// <summary>Serialize a request as NUL-terminated UTF-8.</summary>
    /// <exception cref="ArgumentException">A text is not valid Unicode, or a required value is null.</exception>
    public static byte[] Encode<T>(T request, JsonTypeInfo<T> type, string parameter)
    {
        try
        {
            return Utf8Text.Encode(JsonSerializer.Serialize(request, type), parameter);
        }
        catch (EncoderFallbackException e)
        {
            throw new ArgumentException("The text is not valid Unicode.", parameter, e);
        }
        catch (JsonException e)
        {
            throw new ArgumentException("A required value is missing or not a defined one.", parameter, e);
        }
    }

    public static T Decode<T>(string reply, JsonTypeInfo<T> type)
    {
        try
        {
            return JsonSerializer.Deserialize(reply, type) ?? throw Unreadable();
        }
        catch (JsonException e)
        {
            throw Unreadable(e);
        }
    }

    public static T Decode<T>(JsonElement reply, JsonTypeInfo<T> type)
    {
        try
        {
            return reply.Deserialize(type) ?? throw Unreadable();
        }
        catch (JsonException e)
        {
            throw Unreadable(e);
        }
    }

    public static OkpCoreException Unreadable(Exception? inner = null) =>
        new(OkpCoreFailure.InvalidResponse, "The shared core returned unreadable JSON.", inner);
}

/// <summary>The serializer replaces a lone surrogate, which a Windows file name may contain, with U+FFFD.
/// The core would then act on a different file, so refuse the text instead.</summary>
internal sealed class StrictStringConverter : JsonConverter<string>
{
    public override string? Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) =>
        reader.GetString();

    public override void Write(Utf8JsonWriter writer, string value, JsonSerializerOptions options)
    {
        Utf8Text.RequireUnicode(value);
        writer.WriteStringValue(value);
    }
}

/// <summary>Enum values as snake_case names. A number is not one of them, in either direction.</summary>
internal sealed class SnakeCaseEnumConverter<T>()
    : JsonStringEnumConverter<T>(JsonNamingPolicy.SnakeCaseLower, allowIntegerValues: false) where T : struct, Enum;
