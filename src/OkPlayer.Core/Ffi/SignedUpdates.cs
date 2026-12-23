using System.Text.Json.Serialization;

namespace OkPlayer.Core.Ffi;

public enum UpdateChannel
{
    Beta,
    Stable,
}

public enum UpdateMode
{
    /// <summary>Check and download on its own, then wait for a restart.</summary>
    Background,

    /// <summary>Check on its own and offer the download.</summary>
    Ask,

    /// <summary>Check only when asked to.</summary>
    Off,
}

public enum SignedUpdatePhase
{
    Idle,
    Checking,
    Current,
    Available,
    Skipped,
    CheckFailed,
    Downloading,

    /// <summary>Verified, and waiting for the viewer to restart.</summary>
    Ready,

    /// <summary>Restart was chosen; the offer is checked once more.</summary>
    Confirming,
    RestartPending,
    InstallFailed,
}

/// <param name="Mode">Null for a profile that has not chosen; <paramref name="Automatic"/> decides then.</param>
/// <param name="SkippedBeta">The build skipped on that channel.</param>
/// <param name="SkippedStable">The build skipped on that channel.</param>
/// <param name="Automatic">The switch older versions had instead of a mode. Never set in a view.</param>
public sealed record SignedUpdatePreferences(
    UpdateChannel Channel = UpdateChannel.Beta, UpdateMode? Mode = null,
    string? SkippedBeta = null, string? SkippedStable = null, bool? Automatic = null);

/// <summary>What the shell knows about the installed copy.</summary>
/// <param name="FixturePort">Take the feed from this loopback port, for tests.</param>
/// <param name="FixtureInstall">Whether such a test may install.</param>
public sealed record SignedUpdateInstall(
    string Bundle, string Home, bool Packaged, bool PersistentIdentity, bool ReadOnly, bool UpdaterPresent,
    ushort? FixturePort = null, bool FixtureInstall = false);

public sealed record SignedUpdateConfig(
    string Version, string Build, SignedUpdateInstall Install, SignedUpdatePreferences Preferences);

/// <param name="Sha256">64 lowercase hexadecimal digits.</param>
/// <param name="Key">Its place on the update server.</param>
public sealed record SignedUpdateOffer(string Build, string Version, string Sha256, string Key);

/// <summary>What the viewer chose, or what the updater reported. Times are seconds on the shell's clock.</summary>
[JsonPolymorphic(TypeDiscriminatorPropertyName = "action")]
[JsonDerivedType(typeof(Check), "check")]
[JsonDerivedType(typeof(Choose), "choose")]
[JsonDerivedType(typeof(SetMode), "mode")]
[JsonDerivedType(typeof(Skip), "skip")]
[JsonDerivedType(typeof(Checked), "checked")]
[JsonDerivedType(typeof(CheckFailed), "check_failed")]
[JsonDerivedType(typeof(Download), "download")]
[JsonDerivedType(typeof(Staged), "staged")]
[JsonDerivedType(typeof(InstallFailed), "install_failed")]
[JsonDerivedType(typeof(Restart), "restart")]
[JsonDerivedType(typeof(Confirmed), "confirmed")]
[JsonDerivedType(typeof(RestartRefused), "restart_refused")]
[JsonDerivedType(typeof(ConfirmFailed), "confirm_failed")]
[JsonDerivedType(typeof(StageLost), "stage_lost")]
[JsonDerivedType(typeof(RelaunchFailed), "relaunch_failed")]
public abstract record SignedUpdateAction
{
    private SignedUpdateAction() { }

    /// <param name="Automatic">Nobody asked: refused when too soon after the last one, or when the mode is
    /// <see cref="UpdateMode.Off"/>.</param>
    public sealed record Check(double Now, bool Automatic) : SignedUpdateAction;

    public sealed record Choose(UpdateChannel Channel) : SignedUpdateAction;

    public sealed record SetMode(UpdateMode Mode) : SignedUpdateAction;

    public sealed record Skip : SignedUpdateAction;

    /// <param name="Offer">Null when there is nothing newer.</param>
    public sealed record Checked(double Now, SignedUpdateOffer? Offer) : SignedUpdateAction;

    public sealed record CheckFailed(double Now, string Detail) : SignedUpdateAction;

    public sealed record Download : SignedUpdateAction;

    /// <summary>The download is verified and kept until the restart.</summary>
    public sealed record Staged : SignedUpdateAction;

    public sealed record InstallFailed(string Detail) : SignedUpdateAction;

    public sealed record Restart : SignedUpdateAction;

    /// <summary>The channel still offers the staged build.</summary>
    public sealed record Confirmed : SignedUpdateAction;

    /// <param name="Withdrawn">The staged build was taken back, rather than replaced.</param>
    public sealed record RestartRefused(bool Withdrawn) : SignedUpdateAction;

    public sealed record ConfirmFailed(string Detail) : SignedUpdateAction;

    /// <summary>The updater that kept the staged build has exited.</summary>
    public sealed record StageLost(string Detail) : SignedUpdateAction;

    public sealed record RelaunchFailed(double Now, string Detail) : SignedUpdateAction;
}

/// <summary>What Settings shows, and what the shell must do next.</summary>
/// <param name="Problem">What went wrong, if anything did.</param>
/// <param name="CheckInterval">The shortest and longest wait in seconds before the next automatic check; null
/// for no such checks.</param>
/// <param name="DiscardStage">Set by the last action only: stop the updater that keeps a replaced build.</param>
/// <param name="StartDownload">Set by the last action only: download <paramref name="Offer"/>.</param>
/// <param name="Notice">Set by the last action only: a message to show outside Settings.</param>
/// <param name="Recheck">Set by the last action only: check again now.</param>
public sealed record SignedUpdateView(
    string Version, string Build, SignedUpdatePreferences Preferences, string InstallKind, string? InstallGuidance,
    string FeedUrl, string ReleasesUrl, string? DownloadUrl, double? LastCheck, SignedUpdatePhase Phase,
    string Message, string? Problem, SignedUpdateOffer? Offer, string ModeDescription,
    bool CanCheck, bool CanDownload, bool CanRestart, bool CanSkip, bool CanConfigure, bool Skipped,
    IReadOnlyList<double>? CheckInterval, bool DiscardStage, bool StartDownload, string? Notice, bool Recheck);

/// <summary>
/// The steps of a signed ZIP update (<c>okp_core::signed_update_state</c>), which only the macOS build ships. It
/// decides; the shell checks, downloads and restarts. Safe to call from several threads.
/// </summary>
public sealed class SignedUpdates : IDisposable
{
    private readonly SignedUpdatesHandle _handle;
    private readonly Lock _gate = new();

    /// <exception cref="OkpCoreException">The shared core cannot be used, or has no <c>live-mpv</c>.</exception>
    public unsafe SignedUpdates(SignedUpdateConfig config)
    {
        ArgumentNullException.ThrowIfNull(config);
        fixed (byte* json = CoreJson.Encode(config, SignedUpdateJson.Default.SignedUpdateConfig, nameof(config)))
        {
            OkpCore.EnsureLiveMpv();
            _handle = LiveMpvMethods.okp_zip_updates_new(json);
        }
        if (_handle.IsInvalid)
            throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core refused the update config.");
    }

    /// <summary>Take one step.</summary>
    /// <returns>False when the action does not fit the current phase; nothing changed then.</returns>
    public unsafe bool Apply(SignedUpdateAction action)
    {
        ArgumentNullException.ThrowIfNull(action);
        fixed (byte* json = CoreJson.Encode(action, SignedUpdateJson.Default.SignedUpdateAction, nameof(action)))
            lock (_gate)
                return LiveMpvMethods.okp_zip_updates_apply(_handle, json);
    }

    /// <exception cref="OkpCoreException">The core gave no readable reply.</exception>
    public SignedUpdateView View()
    {
        lock (_gate)
        {
            using var reply = LiveMpvMethods.okp_zip_updates_view(_handle);
            return CoreJson.Decode(reply.Read(), SignedUpdateJson.Default.SignedUpdateView);
        }
    }

    public void Dispose() => _handle.Dispose();
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    GenerationMode = JsonSourceGenerationMode.Metadata,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    Converters = [
        typeof(StrictStringConverter),
        typeof(SnakeCaseEnumConverter<UpdateChannel>),
        typeof(SnakeCaseEnumConverter<UpdateMode>),
        typeof(SnakeCaseEnumConverter<SignedUpdatePhase>),
    ])]
[JsonSerializable(typeof(SignedUpdateConfig))]
[JsonSerializable(typeof(SignedUpdateAction))]
[JsonSerializable(typeof(SignedUpdateView))]
internal sealed partial class SignedUpdateJson : JsonSerializerContext;
