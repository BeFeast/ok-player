namespace OkPlayer.Core.Jellyfin;

public enum JellyfinFailureKind
{
    /// <summary>The server or the core refused; the message says why.</summary>
    Failed,

    /// <summary>The viewer has to sign in again.</summary>
    Expired,

    /// <summary>This account may not open that library.</summary>
    AccessDenied,

    /// <summary>The saved address now belongs to another server.</summary>
    ServerChanged,

    /// <summary>What was typed cannot be sent.</summary>
    InvalidInput,

    /// <summary>The shared core is missing or damaged.</summary>
    CoreUnavailable,

    /// <summary>The player cannot open Jellyfin streams.</summary>
    PlaybackUnavailable,
}

/// <summary>A Jellyfin action failed. The message is meant for the viewer and never holds an address, a password
/// or a token; for the same reason there is no inner exception.</summary>
public sealed class JellyfinException(JellyfinFailureKind kind, string message) : Exception(message)
{
    public JellyfinFailureKind Kind { get; } = kind;
}
