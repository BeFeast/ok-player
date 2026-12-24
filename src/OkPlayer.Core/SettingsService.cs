using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>User preferences. Only the keys whose controls are rendered in the design ship now;
/// later panels add their keys as they land. Defaults are the design's "smart defaults".</summary>
public sealed class AppSettings
{
    // Appearance (design band 9 — fully rendered)
    public string Theme { get; set; } = "Auto";        // "Light" | "Dark" | "Auto": the side of the BeFeast palette
    // Palette choice and the sides Auto remembers (see AppearancePalettes). Null until the user picks one, which
    // reads as BeFeast, so settings files from before palettes keep their look.
    public string? Palette { get; set; }               // "BeFeast" | "Riviera" | "AzureLight" | "Scope" | "Auto"
    public string? LightPalette { get; set; }          // "BeFeast" | "Riviera" | "AzureLight"
    public string? DarkPalette { get; set; }           // "BeFeast" | "Scope"
    public string AccentSource { get; set; } = BrandAccentSource; // "System" | BrandAccentSource

    /// <summary>The stored <see cref="AccentSource"/> value for the app's own palette. The id predates the
    /// current palette; it is kept so existing settings files and the shared settings schema still read it.</summary>
    public const string BrandAccentSource = "OkTeal";
    public string? HistoryLayout { get; set; }         // "List" | "Grid" (see HistoryLayouts); null until the user picks one

    // Playback (design band 9)
    public bool ResumePlayback { get; set; } = true;     // resume from the last position on open
    public bool HideControlsWhenPaused { get; set; } = true; // also auto-hide the OSC when paused, after the same idle timeout
    public double DefaultSpeed { get; set; } = 1.0;      // speed a newly opened file starts at
    public int SkipStep { get; set; } = 5;               // seconds the Left/Right arrows seek

    // Video
    public bool HardwareDecoding { get; set; } = true;   // hwdec auto-safe vs software (applied at engine init)
    public double Brightness { get; set; }               // global mpv picture controls, neutral = 0
    public double Contrast { get; set; }
    public double Saturation { get; set; }
    public double Gamma { get; set; }

    // Audio
    public int DefaultVolume { get; set; } = 100;        // 0..130, the volume the engine starts at
    public bool AudioNormalization { get; set; }         // loudness normalization (night mode) via an mpv audio filter
    public string AudioDevice { get; set; } = "";        // remembered output device (mpv id); "" = mpv's default (auto)

    // Subtitles
    public double SubtitleScale { get; set; } = 1.0;     // default sub-scale (size multiplier)
    public int SubtitlePosition { get; set; } = 100;     // default sub-pos: 100 = bottom, lower = higher
    public string SubtitleStyle { get; set; } = "Default"; // appearance preset key (OkPlayer.Core.SubtitleStyle)

    // Privacy (Integration panel)
    public int HistoryRetentionDays { get; set; } = 0;   // auto-prune history older than N days; 0 = keep forever

    // Updates (About panel) — Velopack auto-update. On by default for the beta program.
    public bool AutoCheckUpdates { get; set; } = true;   // check GitHub for a newer release on launch

    /// <summary>The shared <c>advanced.keybindings</c> config text; blank means all defaults.</summary>
    public string Keybindings { get; set; } = "";

    public int SchemaVersion { get; set; } = SettingsService.SchemaVersion;

    public double VideoAdjustment(VideoAdjustmentKind kind) => kind switch
    {
        VideoAdjustmentKind.Brightness => Brightness,
        VideoAdjustmentKind.Contrast => Contrast,
        VideoAdjustmentKind.Saturation => Saturation,
        VideoAdjustmentKind.Gamma => Gamma,
        _ => throw new ArgumentOutOfRangeException(nameof(kind), kind, null),
    };

    public void SetVideoAdjustment(VideoAdjustmentKind kind, double value)
    {
        value = VideoAdjustments.Normalize(value);
        switch (kind)
        {
            case VideoAdjustmentKind.Brightness: Brightness = value; break;
            case VideoAdjustmentKind.Contrast: Contrast = value; break;
            case VideoAdjustmentKind.Saturation: Saturation = value; break;
            case VideoAdjustmentKind.Gamma: Gamma = value; break;
            default: throw new ArgumentOutOfRangeException(nameof(kind), kind, null);
        }
    }
}

/// <summary>What became of an edited list of shortcuts.</summary>
public enum ShortcutSave
{
    Saved,
    /// <summary>The settings file cannot be read, so the viewer's own shortcuts are not known. Nothing changed.</summary>
    Unread,
    /// <summary>The list was made from other shortcuts than the ones that hold now. Nothing changed; show them
    /// again.</summary>
    Outdated,
    /// <summary>They hold until the player closes; the file could not be written.</summary>
    NotWritten,
}

/// <summary>Why the settings on the screen are not the ones in the file.</summary>
/// <param name="CanTryAgain">Another look at the file may help.</param>
public sealed record SettingsNotice(string Text, bool CanTryAgain);

/// <summary>
/// App settings persisted as the shared, human-readable canonical JSON document at
/// %APPDATA%/OkPlayer/settings.json (no database). The public <see cref="AppSettings"/> facade keeps
/// existing Windows call sites simple while this service reads/writes the same sectioned v2 schema as
/// Linux and preserves fields the Windows shell does not yet understand.
/// </summary>
public sealed class SettingsService
{
    internal const int SchemaVersion = 2;

    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        WriteIndented = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    };

    private readonly ViewerFile? _file; // null when AppData is unreachable — runs without persistence
    private readonly object _lock = new();
    private JsonObject _document = NewCanonicalDocument();

    public AppSettings Current { get; private set; } = new();

    /// <summary>Raised after a save so listeners (player, windows) re-apply appearance changes.</summary>
    public event Action? Changed;

    public SettingsService()
    {
        try
        {
            string dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "OkPlayer");
            Directory.CreateDirectory(dir);
            _file = new ViewerFile(Path.Combine(dir, "settings.json"));
        }
        catch { _file = null; } // can't reach AppData: run with in-memory defaults rather than failing
        Load();
    }

    /// <summary>Test seam: persist to a caller-supplied path instead of %APPDATA%.</summary>
    internal SettingsService(string? path)
    {
        _file = path is null ? null : new ViewerFile(path);
        Load();
    }

    private void Load()
    {
        _seen = Flat(Current);
        if (_file is null)
            return;
        _busyNotice = !_file.Read(Parse);
        _damagedNotice = _file.Damaged;
        SavedRetentionDays = Current.HistoryRetentionDays;
    }

    // While the file cannot be read: the settings as of the last save, and the names of those changed since the start.
    // A setting that was changed and then put back to its default is a choice too.
    private JsonObject _seen = new();
    private readonly HashSet<string> _chosen = new();

    /// <summary>How long history is kept, as the file has it. 0, for ever, as long as that is not known: nothing may be
    /// deleted for a choice that was not saved.</summary>
    public int SavedRetentionDays { get; private set; }

    private bool _busyNotice, _damagedNotice; // the viewer has yet to be told

    /// <summary>What the viewer has to be told about the file, once, or null.</summary>
    public string? TakeNotice()
    {
        string? notice = _damagedNotice ? "Your settings file is damaged. A copy is kept, and defaults are used"
            : _busyNotice && _file is { Newer: true } ? "Your settings are from a newer OK Player. They are kept; defaults are used"
            : _busyNotice && _file is { Unread: true } ? "Your settings can't be read right now. They are kept; defaults are used for now"
            : null;
        _busyNotice = _damagedNotice = false;
        return notice;
    }

    /// <summary>What the Settings window says for as long as the file is not read, or null.</summary>
    /// <param name="shortcuts">For the page of the shortcuts, where nothing can be changed meanwhile.</param>
    public SettingsNotice? UnreadNotice(bool shortcuts)
    {
        lock (_lock)
            return _file switch
            {
                { Newer: true } => new(shortcuts
                    ? "Your settings are from a newer OK Player, so your shortcuts can't be shown or changed here. They are kept."
                    : "Your settings are from a newer OK Player and are kept as they are. Changes to them last until the player closes and are not saved.",
                    CanTryAgain: false),
                { Unread: true } => new(shortcuts
                    ? "Your settings file is in use, so your shortcuts can't be shown or changed right now. They are kept."
                    : "Your settings can't be read right now and are kept as they are. Changes to them last until the player closes, and are saved only once the file can be read.",
                    CanTryAgain: true),
                _ => null,
            };
    }

    /// <summary>Take the settings out of the text of the file. Throws when they are not in it, and then changes
    /// nothing.</summary>
    private void Parse(string raw)
    {
        var document = JsonNode.Parse(raw) as JsonObject ?? throw new JsonException();
        if (document.ContainsKey("version"))
        {
            int version = ReadInt(document, "version") ?? 0;
            if (version > SchemaVersion)
                throw new NewerFileException();
            if (version < 1)
                throw new JsonException();
            Current = ReadCanonical(document);
            _document = document;
        }
        else if (document.ContainsKey("SchemaVersion"))
        {
            // Legacy Windows settings were flat PascalCase. Read them once, then Save writes the
            // canonical v2 shape so Linux and Windows can share this file without losing fields.
            Current = JsonSerializer.Deserialize<AppSettings>(raw, JsonOpts) ?? throw new JsonException();
            _document = NewCanonicalDocument();
        }
        else
            throw new JsonException();
    }

    /// <summary>Read a file that was in use at the start. What the viewer has changed since then is kept; everything
    /// else is as in the file.</summary>
    /// <returns>False while it still cannot be read. It must not be replaced then.</returns>
    private bool CatchUp()
    {
        if (!_file!.Unread)
            return true;
        JsonObject here = Flat(Current);
        foreach (string name in here.Concat(_seen).Select(setting => setting.Key))
            if (!JsonNode.DeepEquals(here[name], _seen[name]))
                _chosen.Add(name);
        _seen = here;
        if (!_file.Read(Parse))
            return false;
        _damagedNotice |= _file.Damaged;
        JsonObject both = Flat(Current);
        foreach (string name in _chosen)
            if (here[name] is { } value)
                both[name] = value.DeepClone();
            else
                both.Remove(name); // null is not written down
        Current = both.Deserialize<AppSettings>(JsonOpts)!;
        return true;
    }

    /// <summary>Have what is in the file, if it was in use until now. What the viewer changed meanwhile is written down
    /// with it.</summary>
    /// <returns>False while it still cannot be read, and <see cref="Current"/> has defaults in place of what is in
    /// it.</returns>
    public bool TryRead()
    {
        if (_file is null)
            return true;
        lock (_lock)
        {
            if (!_file.Unread)
                return true;
            if (!CatchUp())
                return false;
        }
        Save();
        return true;
    }

    /// <summary>Save shortcuts as a whole, unless that would lose some the viewer has not seen.</summary>
    /// <param name="shown">The <see cref="AppSettings.Keybindings"/> the edited list was made from.</param>
    /// <param name="edited">The new ones.</param>
    public ShortcutSave SaveKeybindings(string shown, string edited)
    {
        if (!TryRead())
            return ShortcutSave.Unread;
        if (Current.Keybindings != shown)
            return ShortcutSave.Outdated;
        Current.Keybindings = edited;
        return Save() ? ShortcutSave.Saved : ShortcutSave.NotWritten;
    }

    private static JsonObject Flat(AppSettings settings) => JsonSerializer.SerializeToNode(settings, JsonOpts)!.AsObject();

    /// <summary>Write the current settings to disk and notify listeners.</summary>
    /// <returns>False when they could not be written. They hold until the player closes, and the next save tries
    /// again.</returns>
    public bool Save()
    {
        bool saved = true;
        if (_file is not null)
            lock (_lock)
            {
                saved = CatchUp();
                if (saved)
                {
                    UpdateCanonical(_document, Current);
                    saved = _file.Write(_document.ToJsonString(JsonOpts));
                }
            }
        if (saved)
            SavedRetentionDays = Current.HistoryRetentionDays;
        Changed?.Invoke();
        return saved;
    }

    private static JsonObject NewCanonicalDocument() => new()
    {
        ["version"] = SchemaVersion,
        ["playback"] = new JsonObject(),
        ["audio"] = new JsonObject(),
        ["video"] = new JsonObject(),
        ["updates"] = new JsonObject(),
        ["advanced"] = new JsonObject(),
    };

    private static AppSettings ReadCanonical(JsonObject root)
    {
        var settings = new AppSettings { SchemaVersion = SchemaVersion };
        JsonObject playback = Section(root, "playback");
        JsonObject audio = Section(root, "audio");
        JsonObject video = Section(root, "video");
        JsonObject subtitles = Section(root, "subtitles");
        JsonObject appearance = Section(root, "appearance");
        JsonObject updates = Section(root, "updates");
        JsonObject advanced = Section(root, "advanced");
        JsonObject privacy = Section(root, "privacy");

        settings.DefaultVolume = (int)Math.Round(
            Math.Clamp(ReadDouble(playback, "volume") ?? settings.DefaultVolume, 0.0, 130.0));
        settings.ResumePlayback = ReadBool(playback, "resume") ?? settings.ResumePlayback;
        settings.DefaultSpeed = ReadDouble(playback, "default_speed") ?? settings.DefaultSpeed;
        settings.SkipStep = ReadInt(playback, "skip_step_seconds") ?? settings.SkipStep;
        settings.HideControlsWhenPaused =
            ReadBool(playback, "hide_controls_when_paused") ?? settings.HideControlsWhenPaused;

        settings.AudioNormalization = ReadBool(audio, "normalization") ?? settings.AudioNormalization;
        string audioDevice = (ReadString(audio, "device") ?? "").Trim();
        settings.AudioDevice = audioDevice is not ("" or "auto") ? audioDevice : "";

        string? hwdec = ReadString(video, "hwdec");
        settings.HardwareDecoding = hwdec switch
        {
            "no" => false,
            "auto-safe" => true,
            null => true,
            _ => false,
        };
        settings.Brightness = VideoAdjustments.Normalize(ReadDouble(video, "brightness") ?? 0.0);
        settings.Contrast = VideoAdjustments.Normalize(ReadDouble(video, "contrast") ?? 0.0);
        settings.Saturation = VideoAdjustments.Normalize(ReadDouble(video, "saturation") ?? 0.0);
        settings.Gamma = VideoAdjustments.Normalize(ReadDouble(video, "gamma") ?? 0.0);

        settings.SubtitleScale = ReadDouble(subtitles, "scale") ?? settings.SubtitleScale;
        settings.SubtitlePosition = ReadInt(subtitles, "position") ?? settings.SubtitlePosition;
        settings.SubtitleStyle = ReadString(subtitles, "style") ?? settings.SubtitleStyle;
        settings.Theme = ReadString(appearance, "theme") ?? settings.Theme;
        settings.Palette = ReadString(appearance, "palette");
        settings.LightPalette = ReadString(appearance, "light_palette");
        settings.DarkPalette = ReadString(appearance, "dark_palette");
        settings.AccentSource = ReadString(appearance, "accent_source") ?? settings.AccentSource;
        settings.HistoryLayout = ReadString(appearance, "history_layout");
        settings.AutoCheckUpdates = ReadBool(updates, "auto_check") ?? settings.AutoCheckUpdates;
        settings.Keybindings = ReadString(advanced, "keybindings") ?? "";
        settings.HistoryRetentionDays =
            ReadInt(privacy, "history_retention_days") ?? settings.HistoryRetentionDays;
        return settings;
    }

    private static void UpdateCanonical(JsonObject root, AppSettings settings)
    {
        root["version"] = SchemaVersion;
        JsonObject playback = EnsureSection(root, "playback");
        JsonObject audio = EnsureSection(root, "audio");
        JsonObject video = EnsureSection(root, "video");
        JsonObject subtitles = EnsureSection(root, "subtitles");
        JsonObject appearance = EnsureSection(root, "appearance");
        JsonObject updates = EnsureSection(root, "updates");
        JsonObject privacy = EnsureSection(root, "privacy");
        JsonObject advanced = EnsureSection(root, "advanced");

        playback["volume"] = Math.Clamp(settings.DefaultVolume, 0, 130);
        playback["resume"] = settings.ResumePlayback;
        playback["default_speed"] = settings.DefaultSpeed;
        playback["skip_step_seconds"] = settings.SkipStep;
        playback["hide_controls_when_paused"] = settings.HideControlsWhenPaused;

        audio["normalization"] = settings.AudioNormalization;
        SetOptional(
            audio,
            "device",
            string.IsNullOrWhiteSpace(settings.AudioDevice) ? null : settings.AudioDevice.Trim());

        video["hwdec"] = settings.HardwareDecoding ? "auto-safe" : "no";
        SetVideoAdjustment(video, "brightness", settings.Brightness);
        SetVideoAdjustment(video, "contrast", settings.Contrast);
        SetVideoAdjustment(video, "saturation", settings.Saturation);
        SetVideoAdjustment(video, "gamma", settings.Gamma);

        subtitles["scale"] = settings.SubtitleScale;
        subtitles["position"] = settings.SubtitlePosition;
        subtitles["style"] = settings.SubtitleStyle;
        appearance["theme"] = settings.Theme;
        SetOptional(appearance, "palette", settings.Palette);
        SetOptional(appearance, "light_palette", settings.LightPalette);
        SetOptional(appearance, "dark_palette", settings.DarkPalette);
        appearance["accent_source"] = settings.AccentSource;
        SetOptional(appearance, "history_layout", settings.HistoryLayout);
        updates["auto_check"] = settings.AutoCheckUpdates;
        updates["channel"] = ReadString(updates, "channel") == "candidate" ? "candidate" : "public";
        SetOptional(
            advanced,
            "keybindings",
            string.IsNullOrWhiteSpace(settings.Keybindings) ? null : settings.Keybindings.Trim());
        privacy["history_retention_days"] = settings.HistoryRetentionDays;
        settings.SchemaVersion = SchemaVersion;
    }

    private static void SetVideoAdjustment(JsonObject video, string name, double raw)
    {
        double value = VideoAdjustments.Normalize(raw);
        if (Math.Abs(value - VideoAdjustments.Neutral) < 0.005)
            video.Remove(name);
        else
            video[name] = value;
    }

    private static void SetOptional(JsonObject section, string name, string? value)
    {
        if (value is null)
            section.Remove(name);
        else
            section[name] = value;
    }

    private static JsonObject Section(JsonObject root, string name)
        => root[name] as JsonObject ?? new JsonObject();

    private static JsonObject EnsureSection(JsonObject root, string name)
    {
        if (root[name] is JsonObject section)
            return section;
        section = new JsonObject();
        root[name] = section;
        return section;
    }

    private static string? ReadString(JsonObject section, string name)
        => section[name] is JsonValue value && value.TryGetValue<string>(out string result) ? result : null;

    private static bool? ReadBool(JsonObject section, string name)
        => section[name] is JsonValue value && value.TryGetValue<bool>(out bool result) ? result : null;

    private static int? ReadInt(JsonObject section, string name)
    {
        if (section[name] is not JsonValue value)
            return null;
        if (value.TryGetValue<int>(out int integer))
            return integer;
        if (value.TryGetValue<long>(out long wide) && wide is >= int.MinValue and <= int.MaxValue)
            return (int)wide;
        return null;
    }

    private static double? ReadDouble(JsonObject section, string name)
    {
        if (section[name] is not JsonValue value)
            return null;
        if (value.TryGetValue<double>(out double number) && double.IsFinite(number))
            return number;
        if (value.TryGetValue<long>(out long integer))
            return integer;
        return null;
    }
}
