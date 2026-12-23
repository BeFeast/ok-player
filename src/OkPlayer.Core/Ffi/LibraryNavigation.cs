using System.Text.Json;
using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

/// <summary>A server library: its stable ID and its title.</summary>
public sealed record LibraryEntry(string Id, string Title);

/// <summary>
/// Navigation for one profile's libraries (<c>okp_core::library_navigation</c>), computed by the Rust core.
/// </summary>
/// <param name="Favorites">Every pinned ID, including those the query hides.</param>
/// <param name="Pinned">Matching favorites in pin order.</param>
/// <param name="Others">The remaining matches in server order.</param>
public sealed record LibraryNavigation(
    IReadOnlyList<string> Favorites, IReadOnlyList<string> Pinned, IReadOnlyList<string> Others)
{
    /// <summary>Filter <paramref name="libraries"/> by title and optionally flip one favorite. Null when
    /// the core refuses the input, which it does for a blank library ID.</summary>
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public static unsafe LibraryNavigation? Compute(
        IReadOnlyList<LibraryEntry> libraries, IReadOnlyList<string> favorites, string query, string? toggle = null)
    {
        ArgumentNullException.ThrowIfNull(libraries);
        ArgumentNullException.ThrowIfNull(favorites);
        ArgumentNullException.ThrowIfNull(query);
        OkpCore.EnsureLoaded();

        var request = JsonSerializer.Serialize(
            new LibraryNavigationRequest(libraries, favorites, query, toggle),
            LibraryNavigationJson.Default.LibraryNavigationRequest);
        fixed (byte* json = Utf8Text.Encode(request, nameof(libraries)))
        {
            using var reply = NativeMethods.okp_library_navigation(json);
            if (reply.IsInvalid)
                return null;
            try
            {
                return JsonSerializer.Deserialize(reply.Read(), LibraryNavigationJson.Default.LibraryNavigation);
            }
            catch (JsonException e)
            {
                throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned unreadable JSON.", e);
            }
        }
    }
}

internal sealed record LibraryNavigationRequest(
    IReadOnlyList<LibraryEntry> Libraries, IReadOnlyList<string> Favorites, string Query, string? Toggle);

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(LibraryNavigationRequest))]
[JsonSerializable(typeof(LibraryNavigation))]
internal sealed partial class LibraryNavigationJson : JsonSerializerContext;
