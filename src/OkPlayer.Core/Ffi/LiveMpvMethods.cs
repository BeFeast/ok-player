using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

namespace OkPlayer.Core.Ffi;

/// <summary>
/// The declarations only a core built with the <c>live-mpv</c> feature exports. Call
/// <see cref="OkpCore.EnsureLiveMpv"/> before any of them. The runtime looks a function up at its first
/// call, so the other bindings work with a core that has none of these.
/// </summary>
internal static partial class LiveMpvMethods
{
    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_session_free(nint session);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial SessionHandle okp_session_new(
        byte* configJson, byte* errorBuffer, nuint errorCapacity);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_session_dispatch(SessionHandle session, byte* commandJson);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_session_query(SessionHandle session, byte* queryJson);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial OwnedUtf8Handle okp_session_drain_events(SessionHandle session);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial void okp_session_set_wakeup(
        SessionHandle session, delegate* unmanaged[Cdecl]<nint, void> callback, nint context);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_session_set_jellyfin(SessionHandle session, JellyfinHandle client);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_session_video_click(SessionHandle session, int count);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_session_set_subtitle_clearance(
        SessionHandle session, double surfaceHeight, double obscuredBottom);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_session_set_secondary_subtitle_clearance(
        SessionHandle session, double referenceHeight, double obscuredTop);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_session_copy_preview_frame(
        SessionHandle session, byte* key, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_session_render_create(
        SessionHandle session, delegate* unmanaged[Cdecl]<nint, void> update, nint context, byte* errorBuffer, nuint errorCapacity);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_session_render_update(nint session);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static partial bool okp_session_render(nint session, int width, int height);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial ulong okp_session_render_report_swap(nint session);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_session_render_destroy(nint session);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial MusicHandle okp_music_new(
        byte* stream, nuint start, nuint count, [MarshalAs(UnmanagedType.U1)] bool silent, double volume);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_music_request(MusicHandle player, byte* request);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_music_free(nint player);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial LocalCatalogHandle okp_local_catalog_new(byte* configDir);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_local_catalog_set_private(
        LocalCatalogHandle catalog, [MarshalAs(UnmanagedType.U1)] bool enabled);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_local_catalog_request(
        LocalCatalogHandle catalog, byte* request);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_local_catalog_free(nint catalog);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_is_episode_path(byte* path);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_is_youtube_video_page(byte* url);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_is_public_video_title(byte* title);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_history_poster_key(byte* path, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_history_url_poster_path(byte* url, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_history_url_poster_path_at(
        byte* url, uint index, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_history_poster_decode(
        byte* path, double duration, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_media_frame_decode(
        byte* path, double time, byte* output, nuint outputLength);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial SubtitleServicesHandle okp_subtitle_services_new();

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial SubtitleServicesHandle okp_subtitle_services_for_stream(byte* location);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial SubtitleServicesHandle okp_subtitle_services_for_youtube(
        SessionHandle session, byte* page, byte* title);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial TranscriptionCancelHandle okp_subtitle_services_cancel_token(
        SubtitleServicesHandle client);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_subtitle_services_request(
        SubtitleServicesHandle client, byte* requestJson);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_subtitle_services_free(nint client);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_transcription_cancel(TranscriptionCancelHandle token);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_transcription_cancel_free(nint token);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_scene_context(
        byte* path, double position, double delay, double since, byte* query);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial OwnedUtf8Handle okp_picture_times(
        double through, [MarshalAs(UnmanagedType.U1)] bool recent);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial OwnedUtf8Handle okp_picture_results(byte* input);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial SignedUpdatesHandle okp_zip_updates_new(byte* config);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_zip_updates_apply(SignedUpdatesHandle updates, byte* action);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial OwnedUtf8Handle okp_zip_updates_view(SignedUpdatesHandle updates);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static partial void okp_zip_updates_free(nint updates);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    internal static unsafe partial nuint okp_volume_entry_sanitize(byte* text, byte* buffer, nuint capacity);

    [LibraryImport(NativeMethods.Library)]
    [UnmanagedCallConv(CallConvs = [typeof(CallConvCdecl)])]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static unsafe partial bool okp_volume_entry_level(byte* text, double* level);
}
