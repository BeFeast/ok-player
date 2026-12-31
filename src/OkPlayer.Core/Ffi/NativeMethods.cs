using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// The raw okp-ffi declarations. Call <see cref="OkpCore.EnsureLoaded"/> before any of them: it
/// registers the resolver that maps <see cref="Library"/> to the verified library.
/// </summary>
internal static partial class NativeMethods
{
    internal const string Library = "okp_ffi";

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial double okp_seek_place(byte* location, double played, double target, long elapsedMs, byte startsAgain);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial byte okp_seek_lost(byte* location, byte* message);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial int okp_seek_sample(byte seeking, byte eof, double last, double at, ulong elapsedMs, uint steps);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_string_free(nint text);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlayerMachineHandle okp_player_machine_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_free(nint machine);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlaybackStatus okp_player_machine_status(PlayerMachineHandle machine);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OkpCommandOutcome okp_player_machine_apply_command(
        PlayerMachineHandle machine, OkpCommand* command);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_notify_loaded(PlayerMachineHandle machine, double duration);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_player_machine_notify_ended(PlayerMachineHandle machine, EndReason reason);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_library_navigation(byte* json);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial uint okp_update_interval_seconds();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial uint okp_update_throttle_seconds();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial FeedbackTextHandle okp_feedback_form(byte* directory, ushort testPort);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial FeedbackTextHandle okp_feedback_submit(
        byte* directory, ushort testPort, byte* submission);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial FeedbackTextHandle okp_feedback_discard(
        byte* directory, ushort testPort, byte* token);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_feedback_free(nint response);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_playlist_library_request(byte* configDir, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlaylistPreviewHandle okp_playlist_preview_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_playlist_preview_request(
        PlaylistPreviewHandle preview, byte* dataDir, byte* url);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_playlist_preview_cancel(PlaylistPreviewHandle preview);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_playlist_preview_free(nint preview);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial QueueResumeHandle okp_queue_resume_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_queue_resume_request(QueueResumeHandle handle, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_queue_resume_free(nint handle);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_youtube_tools_request(byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_youtube_playlist_page(byte* url);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_youtube_playlist_request(
        PlaylistPreviewHandle lookup, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial JellyfinHandle okp_jellyfin_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_jellyfin_cancel_reports(JellyfinHandle client);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_jellyfin_film_event(byte* eventJson);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_jellyfin_song_withdrawn(byte* location);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_request(JellyfinHandle client, byte* requestJson);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_ahead(JellyfinHandle client, byte* requestJson);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_jellyfin_free(nint client);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_subtitles(byte* location, int index);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_subtitle_as_written(byte* location, int index);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_focus(byte* location, int actor);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_focus_portrait(byte* location, int actor);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_jellyfin_chapter_frame(
        byte* location, double start, double end, byte* pixels, nuint capacity);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_jellyfin_people(byte* location, double seconds);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_local_scene_movie(byte* path);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial OwnedUtf8Handle okp_reference_scene_at(
        double seconds, [MarshalAs(UnmanagedType.U1)] bool originalAudio);

    // The YouTube page. Every build of the core has it, also one without live-mpv.
    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial YouTubePageHandle okp_youtube_new(
        byte* directory, [MarshalAs(UnmanagedType.U1)] bool privateSession);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_youtube_request(YouTubePageHandle page, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_youtube_free(nint page);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_url_start_time(byte* url, double* seconds);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial nuint okp_poster_sample_offsets(double duration, double* output, nuint capacity);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PosterLight okp_poster_light(double luma);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial PlaybackPosterHandle okp_playback_poster_new();

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_playback_poster_begin(PlaybackPosterHandle sampler, double position, double duration);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_playback_poster_is_better(PlaybackPosterHandle sampler, double luma);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_playback_poster_keep(PlaybackPosterHandle sampler, double luma);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_playback_poster_free(nint sampler);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial SaveVideoHandle okp_save_video_new(
        byte* directory, [MarshalAs(UnmanagedType.U1)] bool privateSession);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_save_video_request(SaveVideoHandle save, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_save_video_page(byte* page);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_save_video_free(nint save);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial LocalCatalogHandle okp_local_catalog_new(byte* configDir);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_local_catalog_set_private(
        LocalCatalogHandle catalog, [MarshalAs(UnmanagedType.U1)] bool enabled);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_local_catalog_request(
        LocalCatalogHandle catalog, byte* request);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_local_catalog_free(nint catalog);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_is_episode_path(byte* path);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial KaraokeHandle okp_karaoke_new(byte* directory, byte* cacheDirectory, byte* ffmpeg);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_karaoke_request(KaraokeHandle karaoke, byte* request, byte* tracks);

    [LibraryImport(Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_karaoke_free(nint karaoke);
}

internal enum OkpCommandKind
{
    Open = 0,
    Close = 1,
    Seek = 2,
    SetPaused = 3,
    TogglePause = 4,
    SelectTrack = 5,
    SetSubtitleDelay = 6,
    SetSpeed = 7,
    SetVolume = 8,
    RequestScreenshot = 9,
}

/// <summary><c>OkpCommand</c>. Rust <c>bool</c> is one byte, hence the <c>byte</c> fields; only 0 and 1
/// are valid.</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct OkpCommand
{
    public OkpCommandKind Kind;
    public byte* Source;
    public byte SourceIsUrl;
    public double ResumeFrom;
    public long InitialAudio;
    public long InitialSubtitle;
    public double Value;
    public SeekMode SeekMode;
    public byte Flag;
    public TrackKind TrackKind;
    public long TrackId;

    /// <summary>A command with every optional field at its "none" sentinel.</summary>
    public static OkpCommand Of(OkpCommandKind kind) => new()
    {
        Kind = kind,
        ResumeFrom = -1,
        InitialAudio = -1,
        InitialSubtitle = -1,
        TrackId = -1,
    };
}

[StructLayout(LayoutKind.Sequential)]
internal struct OkpCommandOutcome
{
    public CommandOutcomeKind Kind;
    public ulong RequestId;
    public RejectReason RejectReason;
}
