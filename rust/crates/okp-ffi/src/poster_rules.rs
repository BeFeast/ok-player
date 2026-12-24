//! The rules of [`okp_core::poster_frame`] for a shell that decodes frames with an
//! engine of its own: the Windows shell (#1520). The core decides where to look and
//! what is too dark; the shell only decodes, measures and stores.
use okp_core::poster_frame::{
    PlaybackPosterSampler, PosterFrameScorer, PosterVerdict, poster_sample_offsets,
};

/// What the mean luma (0-255) of a frame makes of it as a poster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum OkpPosterLight {
    /// It would read as a black block.
    Black = 0,
    /// It will do when no brighter frame is found.
    Usable = 1,
    /// Clearly lit: there is no need to look further.
    Lit = 2,
}

/// The seconds to sample in a film, in order. `duration` is 0 or not finite when
/// unknown. Returns how many there are and writes them when `capacity` is enough.
///
/// # Safety
/// `output` must be null or point to `capacity` writable `f64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_poster_sample_offsets(
    duration: f64,
    output: *mut f64,
    capacity: usize,
) -> usize {
    let offsets = poster_sample_offsets(duration);
    if !output.is_null() && capacity >= offsets.len() {
        unsafe { std::ptr::copy_nonoverlapping(offsets.as_ptr(), output, offsets.len()) };
    }
    offsets.len()
}

/// Judge a frame. A luma that is not finite counts as black.
#[unsafe(no_mangle)]
pub extern "C" fn okp_poster_light(luma: f64) -> OkpPosterLight {
    let mut scorer = PosterFrameScorer::new();
    scorer.observe(0.0, luma);
    match scorer.verdict() {
        _ if scorer.is_satisfied() => OkpPosterLight::Lit,
        PosterVerdict::Usable { .. } => OkpPosterLight::Usable,
        PosterVerdict::Unusable | PosterVerdict::NoFrame => OkpPosterLight::Black,
    }
}

/// Which frames of one playback of an online video to capture for its poster.
pub struct OkpPlaybackPoster(PlaybackPosterSampler);

/// Free it with okp_playback_poster_free. Calls on one sampler must not overlap.
#[unsafe(no_mangle)]
pub extern "C" fn okp_playback_poster_new() -> *mut OkpPlaybackPoster {
    Box::into_raw(Box::new(
        OkpPlaybackPoster(PlaybackPosterSampler::default()),
    ))
}

/// Whether to capture the frame at `position` now; true counts as an attempt.
/// A `position` or `duration` that is not finite is unknown.
///
/// # Safety
/// `sampler` must be null or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playback_poster_begin(
    sampler: *mut OkpPlaybackPoster,
    position: f64,
    duration: f64,
) -> bool {
    let known = |seconds: f64| seconds.is_finite().then_some(seconds);
    unsafe { sampler.as_mut() }
        .is_some_and(|sampler| sampler.0.begin_attempt(known(position), known(duration)))
}

/// Whether the frame of the latest attempt is usable and brighter than the one kept
/// so far. Ask before it is kept.
///
/// # Safety
/// `sampler` must be null or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playback_poster_is_better(
    sampler: *const OkpPlaybackPoster,
    luma: f64,
) -> bool {
    unsafe { sampler.as_ref() }.is_some_and(|sampler| sampler.0.is_better(luma))
}

/// The captured frame is stored: only a brighter one replaces it.
///
/// # Safety
/// `sampler` must be null or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playback_poster_keep(sampler: *mut OkpPlaybackPoster, luma: f64) {
    if let Some(sampler) = unsafe { sampler.as_mut() } {
        sampler.0.keep(luma);
    }
}

/// # Safety
/// `sampler` must be null or a handle from okp_playback_poster_new that no call
/// still uses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_playback_poster_free(sampler: *mut OkpPlaybackPoster) {
    if !sampler.is_null() {
        drop(unsafe { Box::from_raw(sampler) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okp_core::poster_frame::{POSTER_LIT_ENOUGH, POSTER_MIN_USABLE_LUMA};
    use std::ptr;

    #[test]
    fn offsets_are_those_of_the_core_and_a_small_buffer_stays_as_it_was() {
        for duration in [6000.0, 5.0, 0.0, f64::NAN] {
            let expected = poster_sample_offsets(duration);
            let mut output = [-1.0; 16];
            let count =
                unsafe { okp_poster_sample_offsets(duration, output.as_mut_ptr(), output.len()) };
            assert_eq!(&output[..count], &expected[..]);
        }
        let mut short = [-1.0; 3];
        assert_eq!(
            unsafe { okp_poster_sample_offsets(6000.0, short.as_mut_ptr(), 3) },
            7
        );
        assert_eq!(short, [-1.0; 3]);
        assert_eq!(
            unsafe { okp_poster_sample_offsets(6000.0, ptr::null_mut(), 0) },
            7
        );
    }

    #[test]
    fn light_follows_the_thresholds_of_the_core() {
        for (luma, light) in [
            (f64::NAN, OkpPosterLight::Black),
            (0.0, OkpPosterLight::Black),
            (POSTER_MIN_USABLE_LUMA - 0.1, OkpPosterLight::Black),
            (POSTER_MIN_USABLE_LUMA, OkpPosterLight::Usable),
            (POSTER_LIT_ENOUGH - 0.1, OkpPosterLight::Usable),
            (POSTER_LIT_ENOUGH, OkpPosterLight::Lit),
        ] {
            assert_eq!(okp_poster_light(luma), light, "{luma}");
        }
    }

    #[test]
    fn a_playback_is_sampled_until_a_lit_frame_is_kept() {
        let sampler = okp_playback_poster_new();
        unsafe {
            assert!(okp_playback_poster_begin(sampler, 0.0, 600.0));
            assert!(!okp_playback_poster_is_better(sampler, 5.0));
            assert!(!okp_playback_poster_begin(sampler, 1.0, 600.0));
            assert!(okp_playback_poster_begin(sampler, 3.0, 600.0));
            assert!(okp_playback_poster_is_better(sampler, 30.0));
            okp_playback_poster_keep(sampler, 30.0);
            assert!(!okp_playback_poster_begin(sampler, f64::NAN, f64::NAN));
            assert!(okp_playback_poster_begin(sampler, 10.0, f64::NAN));
            assert!(!okp_playback_poster_is_better(sampler, 25.0));
            okp_playback_poster_keep(sampler, 90.0);
            assert!(!okp_playback_poster_begin(sampler, 500.0, 600.0));
            okp_playback_poster_free(sampler);

            assert!(!okp_playback_poster_begin(ptr::null_mut(), 0.0, 1.0));
            assert!(!okp_playback_poster_is_better(ptr::null(), 90.0));
            okp_playback_poster_keep(ptr::null_mut(), 90.0);
            okp_playback_poster_free(ptr::null_mut());
        }
    }
}
