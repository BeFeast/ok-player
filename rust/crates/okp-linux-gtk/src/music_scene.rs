//! Startup hooks that drive the Music lane through its real code paths, for visual smoke
//! and playback checks without a pointer.
//!
//! `OKP_MUSIC_SCENE=music|now` waits for a launched film to load, plays track
//! `OKP_MUSIC_SCENE_TRACK` (1-based, default 2) of album `OKP_MUSIC_SCENE_ALBUM` (default the
//! first album) from `OKP_MUSIC_SCENE_AT` seconds, which parks the film, then opens Music or
//! Now Playing.
//!
//! `OKP_MEDIA_LANES_EXERCISE=<album title>` plays the launched film, switches to the album,
//! back to the film with the return pill's swap and to the album again, and prints the
//! positions each lane stopped at and resumed from, with a PASS or FAIL verdict.

use super::*;
use okp_core::media_lanes::MediaLane;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    WaitFilm { since: Instant },
    Done,
}

pub(crate) fn install(surface: &EmptySurface, state: &Rc<RefCell<PlayerState>>) {
    if let Ok(scene) = env::var("OKP_MUSIC_SCENE") {
        install_scene(surface, state, scene);
    }
    if let Ok(album) = env::var("OKP_MEDIA_LANES_EXERCISE") {
        install_exercise(surface, state, album);
    }
}

fn observed(state: &Rc<RefCell<PlayerState>>) -> Option<okp_mpv::PlaybackState> {
    state
        .borrow()
        .mpv
        .as_ref()
        .map(Mpv::observed_playback_state)
}

fn film_requested() -> bool {
    env::args_os()
        .skip(1)
        .any(|arg| okp_core::media_formats::is_media(Path::new(&arg)))
}

fn install_scene(surface: &EmptySurface, state: &Rc<RefCell<PlayerState>>, scene: String) {
    let surface = surface.clone();
    let state = Rc::clone(state);
    let step = Cell::new(Step::WaitFilm {
        since: Instant::now(),
    });
    let wants_film = film_requested();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Step::WaitFilm { since } = step.get() else {
            return glib::ControlFlow::Break;
        };
        let film_ready = {
            let s = state.borrow();
            crate::playback::has_loaded_media_state(&s) && s.pending_resume.is_none()
        } && observed(&state)
            .is_some_and(|p| p.duration.unwrap_or(0.0) > 0.0 && p.time_pos.unwrap_or(0.0) > 1.0);
        let waited = since.elapsed() > Duration::from_secs(8);
        if wants_film && !film_ready && !waited {
            return glib::ControlFlow::Continue;
        }
        surface.music.scan_now();
        let album = env::var("OKP_MUSIC_SCENE_ALBUM")
            .ok()
            .and_then(|title| surface.music.album(&title))
            .or_else(|| surface.music.first_album());
        let track = env::var("OKP_MUSIC_SCENE_TRACK")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(2)
            .saturating_sub(1);
        let at = env::var("OKP_MUSIC_SCENE_AT")
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(79.0);
        if let Some(album) = album {
            crate::music_lane::play_album_track(&state, &album, track, at);
        }
        if scene == "now" || scene == "now-queue" {
            surface.show_now_playing();
            if scene == "now-queue" {
                surface.set_music_queue_open(true);
            }
        } else {
            surface.show_music();
        }
        step.set(Step::Done);
        glib::ControlFlow::Break
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Exercise {
    Film {
        since: Instant,
    },
    Album {
        since: Instant,
        film_left: f64,
    },
    FilmBack {
        since: Instant,
        film_left: f64,
        album_left: f64,
        film_resumed: Option<f64>,
    },
    AlbumBack {
        since: Instant,
        film_left: f64,
        album_left: f64,
        film_resumed: f64,
        film_left_again: f64,
        album_resumed: Option<f64>,
    },
}

fn install_exercise(surface: &EmptySurface, state: &Rc<RefCell<PlayerState>>, album_title: String) {
    let surface = surface.clone();
    let state = Rc::clone(state);
    let phase = Cell::new(Exercise::Film {
        since: Instant::now(),
    });
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let position = observed(&state).and_then(|p| p.time_pos).unwrap_or(0.0);
        let lane = state.borrow().lanes.active();
        let queue_len = state.borrow().playlist.list().len();
        match phase.get() {
            Exercise::Film { since } => {
                if since.elapsed() > Duration::from_secs(30) {
                    eprintln!("media-lanes-exercise FAIL film never played");
                    return glib::ControlFlow::Break;
                }
                if position < 6.0 {
                    return glib::ControlFlow::Continue;
                }
                surface.music.scan_now();
                let Some(album) = surface.music.album(&album_title) else {
                    eprintln!("media-lanes-exercise FAIL album '{album_title}' not in library");
                    return glib::ControlFlow::Break;
                };
                eprintln!(
                    "media-lanes-exercise film playing at {position:.3}s queue={queue_len}; choosing '{}'",
                    album.title
                );
                if !crate::music_lane::play_album_track(&state, &album, 0, 0.0) {
                    eprintln!("media-lanes-exercise FAIL album did not load");
                    return glib::ControlFlow::Break;
                }
                surface.show_music();
                phase.set(Exercise::Album {
                    since: Instant::now(),
                    film_left: state
                        .borrow()
                        .lanes
                        .parked()
                        .map(|p| p.position)
                        .unwrap_or(f64::NAN),
                });
            }
            Exercise::Album { since, film_left } => {
                if lane != MediaLane::Music
                    || position < 4.0
                    || since.elapsed() < Duration::from_secs(4)
                {
                    return glib::ControlFlow::Continue;
                }
                eprintln!(
                    "media-lanes-exercise album playing at {position:.3}s queue={queue_len}; film parked at {film_left:.3}s; return pill"
                );
                crate::music_lane::swap_lanes(&state);
                surface.close_browse();
                let album_left = state
                    .borrow()
                    .lanes
                    .parked()
                    .map(|p| p.position)
                    .unwrap_or(f64::NAN);
                phase.set(Exercise::FilmBack {
                    since: Instant::now(),
                    film_left,
                    album_left,
                    film_resumed: None,
                });
            }
            Exercise::FilmBack {
                since,
                film_left,
                album_left,
                film_resumed,
            } => {
                let pending = state.borrow().pending_resume.is_some();
                let resumed = match film_resumed {
                    Some(value) => value,
                    None if !pending
                        && lane == MediaLane::Video
                        && since.elapsed() > Duration::from_millis(900)
                        && state.borrow().media_load_state
                            == network_media::MediaLoadState::Playing =>
                    {
                        eprintln!(
                            "media-lanes-exercise film resumed at {position:.3}s queue={queue_len}"
                        );
                        phase.set(Exercise::FilmBack {
                            since,
                            film_left,
                            album_left,
                            film_resumed: Some(position),
                        });
                        return glib::ControlFlow::Continue;
                    }
                    None => return glib::ControlFlow::Continue,
                };
                if since.elapsed() < Duration::from_secs(4) {
                    return glib::ControlFlow::Continue;
                }
                eprintln!(
                    "media-lanes-exercise film playing at {position:.3}s; album parked at {album_left:.3}s; Play in Music bar"
                );
                surface.show_music();
                crate::music_lane::toggle_music(&state);
                let film_left_again = state
                    .borrow()
                    .lanes
                    .parked()
                    .map(|p| p.position)
                    .unwrap_or(f64::NAN);
                phase.set(Exercise::AlbumBack {
                    since: Instant::now(),
                    film_left,
                    album_left,
                    film_resumed: resumed,
                    film_left_again,
                    album_resumed: None,
                });
            }
            Exercise::AlbumBack {
                since,
                film_left,
                album_left,
                film_resumed,
                film_left_again,
                album_resumed,
            } => {
                let pending = state.borrow().pending_resume.is_some();
                let resumed = match album_resumed {
                    Some(value) => value,
                    None if !pending
                        && lane == MediaLane::Music
                        && since.elapsed() > Duration::from_millis(900)
                        && state.borrow().media_load_state
                            == network_media::MediaLoadState::Playing =>
                    {
                        eprintln!(
                            "media-lanes-exercise album resumed at {position:.3}s queue={queue_len}"
                        );
                        phase.set(Exercise::AlbumBack {
                            since,
                            film_left,
                            album_left,
                            film_resumed,
                            film_left_again,
                            album_resumed: Some(position),
                        });
                        return glib::ControlFlow::Continue;
                    }
                    None => return glib::ControlFlow::Continue,
                };
                if since.elapsed() < Duration::from_secs(3) {
                    return glib::ControlFlow::Continue;
                }
                // Read about a second after each swap: the lane resumes where it left off
                // and has played on for up to that second.
                let film_ok = (film_left - 0.25..=film_left + 1.6).contains(&film_resumed);
                let album_ok = (album_left - 0.25..=album_left + 1.6).contains(&resumed);
                let parked_film = state
                    .borrow()
                    .lanes
                    .parked()
                    .map(|p| (p.queue.list().len(), p.position));
                eprintln!(
                    "media-lanes-exercise {} film left={film_left:.3}s resumed={film_resumed:.3}s left-again={film_left_again:.3}s; album left={album_left:.3}s resumed={resumed:.3}s now={position:.3}s; film queue parked={parked_film:?}; album queue={queue_len}",
                    if film_ok && album_ok { "PASS" } else { "FAIL" }
                );
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}
