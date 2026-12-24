namespace OkPlayer.Core.Ffi;

/// <summary>The rules every shell shares for the picture of a film or an online video
/// (<c>okp_core::poster_frame</c>).</summary>
public sealed class PosterRules : IPosterRules
{
    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public unsafe IReadOnlyList<double> Offsets(double? duration)
    {
        OkpCore.EnsureLoaded();
        // Two calls: the first only asks for the count.
        nuint count = NativeMethods.okp_poster_sample_offsets(duration ?? 0, null, 0);
        var offsets = new double[count];
        fixed (double* output = offsets)
            if (NativeMethods.okp_poster_sample_offsets(duration ?? 0, output, count) != count)
                throw new OkpCoreException(OkpCoreFailure.InvalidResponse, "The shared core returned other offsets.");
        return offsets;
    }

    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public PosterLight Judge(double luma)
    {
        OkpCore.EnsureLoaded();
        return NativeMethods.okp_poster_light(luma);
    }

    /// <exception cref="OkpCoreException">The shared core cannot be used.</exception>
    public IPlaybackPosterSampler Sampler()
    {
        OkpCore.EnsureLoaded();
        return new Playback(NativeMethods.okp_playback_poster_new());
    }

    private sealed class Playback(PlaybackPosterHandle handle) : IPlaybackPosterSampler
    {
        public bool Begin(double position, double duration) =>
            NativeMethods.okp_playback_poster_begin(handle, position, duration > 0 ? duration : double.NaN);

        public bool IsBetter(double luma) => NativeMethods.okp_playback_poster_is_better(handle, luma);

        public void Keep(double luma) => NativeMethods.okp_playback_poster_keep(handle, luma);

        public void Dispose() => handle.Dispose();
    }
}
