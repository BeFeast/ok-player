using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;

namespace OkPlayer.Core.Music;

/// <summary>How a change of the music folder list ended. Anything but <see cref="Done"/> changed nothing.</summary>
public enum MusicFolderEdit
{
    Done,
    /// <summary>The folder is on the list already, or was not on it when it was to be removed.</summary>
    Unchanged,
    /// <summary>Not a full folder path.</summary>
    NotAFolder,
    /// <summary>A private session writes nothing.</summary>
    Private,
    /// <summary>The list could not be read or written.</summary>
    NotSaved,
}

/// <summary>The music folders the user picked, kept in <c>%APPDATA%\OkPlayer\music-folders.json</c>. A folder that
/// is away stays on the list: only the user takes one off.</summary>
public sealed class MusicFolderStore
{
    private sealed class Stored
    {
        [JsonPropertyName("folders")] public List<string?>? Folders { get; set; }
    }

    internal static readonly StringComparer Paths =
        OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal;

    private static readonly JsonSerializerOptions Json = new() { WriteIndented = true };

    private readonly string? _path;
    private readonly Func<bool> _isPrivate;
    private List<string> _folders = [];
    private bool _loaded;
    private bool _broken; // the file is not a list this app can read

    /// <param name="path">The file, or null when there is no place to keep one.</param>
    /// <param name="isPrivate">Asked before every change.</param>
    public MusicFolderStore(string? path, Func<bool> isPrivate)
    {
        (_path, _isPrivate) = (path, isPrivate);
        Load();
    }

    /// <summary>The usual file under <c>%APPDATA%</c>.</summary>
    public static string? DefaultPath
    {
        get
        {
            string data = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
            return data.Length == 0 ? null : Path.Combine(data, "OkPlayer", "music-folders.json");
        }
    }

    /// <summary>The folders in the order they were added.</summary>
    public IReadOnlyList<string> Folders
    {
        get
        {
            if (!_loaded)
                Load();
            return _folders;
        }
    }

    /// <summary>A private session is on: the list can be used but not changed.</summary>
    public bool ReadOnly => _isPrivate();

    public MusicFolderEdit Add(string folder)
    {
        if (ReadOnly)
            return MusicFolderEdit.Private;
        if (Normalize(folder) is not { } path)
            return MusicFolderEdit.NotAFolder;
        if (!_loaded && !Load())
            return MusicFolderEdit.NotSaved; // unknown folders may be in there
        return _folders.Contains(path, Paths) ? MusicFolderEdit.Unchanged : Replace([.. _folders, path]);
    }

    public MusicFolderEdit Remove(string folder)
    {
        if (ReadOnly)
            return MusicFolderEdit.Private;
        if (Normalize(folder) is not { } path || !_folders.Contains(path, Paths))
            return MusicFolderEdit.Unchanged;
        return Replace(_folders.Where(known => !Paths.Equals(known, path)).ToList());
    }

    /// <summary>One spelling for a folder: absolute, without <c>..</c> and without a separator at the end. Null when
    /// it is not a full path.</summary>
    internal static string? Normalize(string? folder)
    {
        try
        {
            return string.IsNullOrWhiteSpace(folder) || !Path.IsPathFullyQualified(folder)
                ? null
                : Path.TrimEndingDirectorySeparator(Path.GetFullPath(folder));
        }
        catch (Exception ex) when (ex is ArgumentException or NotSupportedException or IOException) { return null; }
    }

    /// <summary>False when a file is there and cannot be read now. It must not be replaced then, or a short lock by a
    /// virus scanner would cost the user the list.</summary>
    private bool Load()
    {
        try
        {
            if (_path is not null && File.Exists(_path))
                _folders = Parse(File.ReadAllText(_path));
            return _loaded = true;
        }
        catch (JsonException)
        {
            _broken = true;
            return _loaded = true;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
    }

    private static List<string> Parse(string json) =>
        (JsonSerializer.Deserialize<Stored>(json)?.Folders ?? [])
        .Select(Normalize).OfType<string>().Distinct(Paths).ToList();

    private MusicFolderEdit Replace(List<string> folders)
    {
        if (_broken)
        {
            // Keep what is there beside the new list instead of writing over it.
            try { File.Copy(_path!, _path + ".unreadable", overwrite: true); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return MusicFolderEdit.NotSaved; }
            _broken = false;
        }
        if (_path is not null && !Save(_path, JsonSerializer.Serialize(new Stored { Folders = [.. folders] }, Json)))
            return MusicFolderEdit.NotSaved;
        _folders = folders;
        return MusicFolderEdit.Done;
    }

    private static bool Save(string path, string json)
    {
        // Defender and the search indexer lock a new file for a moment, as in SettingsService.
        for (int attempt = 0; ; attempt++)
        {
            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                File.WriteAllText(path + ".tmp", json);
                File.Move(path + ".tmp", path, overwrite: true);
                return true;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                if (attempt == 8)
                    return false;
                Thread.Sleep(30);
            }
        }
    }
}
