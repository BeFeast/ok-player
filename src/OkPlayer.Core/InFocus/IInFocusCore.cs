using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.InFocus;

/// <summary>What In Focus asks the shared core. Every call may block, so the session makes them on a worker.</summary>
public interface IInFocusCore
{
    /// <inheritdoc cref="ReferenceFilm.Identify"/>
    FilmDetails? LocalFilm(string path);

    /// <inheritdoc cref="ReferenceFilm.SceneAt"/>
    SceneNotes? SceneAt(double seconds, bool originalAudio);

    /// <inheritdoc cref="JellyfinMedia.Details"/>
    FilmDetails? StreamFilm(string location, int? actor);

    /// <inheritdoc cref="JellyfinMedia.PeopleAt"/>
    JellyfinPeople? PeopleAt(string location, double seconds);

    /// <inheritdoc cref="JellyfinMedia.Portrait"/>
    byte[]? Portrait(string location, int actor);
}

/// <summary>The shared core itself.</summary>
public sealed class InFocusCore : IInFocusCore
{
    public FilmDetails? LocalFilm(string path) => ReferenceFilm.Identify(path);

    public SceneNotes? SceneAt(double seconds, bool originalAudio) => ReferenceFilm.SceneAt(seconds, originalAudio);

    public FilmDetails? StreamFilm(string location, int? actor) => JellyfinMedia.Details(location, actor);

    public JellyfinPeople? PeopleAt(string location, double seconds) => JellyfinMedia.PeopleAt(location, seconds);

    public byte[]? Portrait(string location, int actor) => JellyfinMedia.Portrait(location, actor);
}
