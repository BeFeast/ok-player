//! A portrait phone video as the macOS player shows and captures it: the caller-owned OpenGL
//! renderer with advanced control, on its own thread. No window is needed for that.
//!
//! The turn is libmpv's own here. The filters that turn the picture for the software renderer
//! (see `upright`) are not in the FFmpeg that this player ships.
use super::*;
use okp_test_fixtures::unique_temp_dir;
use std::ops::Range;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Instant;

/// The framebuffer is a square of this many pixels, and the stored video is 64 by 36.
const SIDE: usize = 64;

#[link(name = "OpenGL", kind = "framework")]
unsafe extern "C" {
    fn CGLChoosePixelFormat(wanted: *const c_int, format: *mut *mut c_void, n: *mut c_int)
    -> c_int;
    fn CGLCreateContext(
        format: *mut c_void,
        share: *mut c_void,
        context: *mut *mut c_void,
    ) -> c_int;
    fn CGLSetCurrentContext(context: *mut c_void) -> c_int;
    fn CGLDestroyContext(context: *mut c_void) -> c_int;
    fn CGLDestroyPixelFormat(format: *mut c_void) -> c_int;
    fn glGenFramebuffers(n: c_int, names: *mut u32);
    fn glBindFramebuffer(target: u32, name: u32);
    fn glGenRenderbuffers(n: c_int, names: *mut u32);
    fn glBindRenderbuffer(target: u32, name: u32);
    fn glRenderbufferStorage(target: u32, format: u32, width: c_int, height: c_int);
    fn glFramebufferRenderbuffer(target: u32, attachment: u32, kind: u32, name: u32);
    fn glCheckFramebufferStatus(target: u32) -> u32;
    fn glReadPixels(
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
        format: u32,
        kind: u32,
        pixels: *mut c_void,
    );
}

const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_RENDERBUFFER: u32 = 0x8D41;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_RGBA8: u32 = 0x8058;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

/// An OpenGL 3.2 context with one framebuffer, current on the calling thread.
fn offscreen_context() -> (*mut c_void, *mut c_void, u32) {
    // kCGLPFAOpenGLProfile, kCGLOGLPVersion_3_2_Core
    let wanted = [99, 0x3200, 0];
    let (mut format, mut context, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
    let (mut frame, mut color) = (0, 0);
    let side = SIDE as c_int;
    unsafe {
        assert_eq!(
            CGLChoosePixelFormat(wanted.as_ptr(), &mut format, &mut count),
            0
        );
        assert_eq!(CGLCreateContext(format, ptr::null_mut(), &mut context), 0);
        assert_eq!(CGLSetCurrentContext(context), 0);
        glGenFramebuffers(1, &mut frame);
        glBindFramebuffer(GL_FRAMEBUFFER, frame);
        glGenRenderbuffers(1, &mut color);
        glBindRenderbuffer(GL_RENDERBUFFER, color);
        glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8, side, side);
        glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color);
        assert_eq!(
            glCheckFramebufferStatus(GL_FRAMEBUFFER),
            GL_FRAMEBUFFER_COMPLETE
        );
    }
    (format, context, frame)
}

/// Four bytes per pixel, the first row on top.
#[derive(Clone, Default)]
struct Picture {
    width: usize,
    height: usize,
    stride: usize,
    pixels: Vec<u8>,
}

impl Picture {
    /// Mean brightness of a part of the picture, given in percent of its sides.
    fn mean(&self, x: Range<usize>, y: Range<usize>) -> f64 {
        let rows = y.start * self.height / 100..y.end * self.height / 100;
        let columns = x.start * self.width / 100..x.end * self.width / 100;
        let count = (rows.len() * columns.len()).max(1);
        let sum: u64 = rows
            .flat_map(|row| columns.clone().map(move |column| (row, column)))
            .map(|(row, column)| u64::from(self.pixels[row * self.stride + column * 4 + 1]))
            .sum();
        sum as f64 / count as f64
    }

    fn sides(&self) -> [f64; 4] {
        [
            self.mean(45..55, 5..25),
            self.mean(45..55, 75..95),
            self.mean(5..25, 45..55),
            self.mean(75..95, 45..55),
        ]
    }
}

/// Stored 64 by 36, its left half white and its right half black, with the quarter turn of a
/// portrait phone clip. Upright, its top is white.
fn phone_clip(root: &Path) -> std::path::PathBuf {
    let (plain, turned) = (root.join("plain.mp4"), root.join("turned.mp4"));
    let run = |args: &[&str]| {
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .status()
            .expect("ffmpeg is required for this test");
        assert!(status.success());
    };
    let (plain_name, turned_name) = (plain.to_str().unwrap(), turned.to_str().unwrap());
    let halves = "color=c=white:s=64x36:r=10:d=8,drawbox=x=32:y=0:w=32:h=36:color=black:t=fill,format=yuv420p";
    #[rustfmt::skip]
    run(&["-f", "lavfi", "-i", halves, "-c:v", "mpeg4", "-q:v", "2", plain_name]);
    #[rustfmt::skip]
    run(&["-display_rotation:v:0", "-90", "-i", plain_name, "-c", "copy", turned_name]);
    turned
}

/// The render context has to be gone before the engine, also when the test fails.
struct Rendering {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Rendering {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let ended = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            ended.expect("the render thread should exit");
        }
    }
}

#[test]
fn a_portrait_video_is_upright_on_screen_and_in_a_screenshot() {
    let root = unique_temp_dir("okp-upright-opengl");
    let clip = phone_clip(root.path());
    let options = [
        ("ao".to_owned(), "null".to_owned()),
        ("loop-file".to_owned(), "inf".to_owned()),
    ];
    let mut mpv = Mpv::new_with_options("no", &options).expect("libmpv");
    mpv.start_event_pump_without_audio_devices();

    let shown = Arc::new(Mutex::new(Picture::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, is_ready) = mpsc::channel();
    let thread = {
        let (shown, stop) = (Arc::clone(&shown), Arc::clone(&stop));
        let handle = mpv.handle.as_ptr() as usize;
        std::thread::spawn(move || {
            let (format, context, framebuffer) = offscreen_context();
            let (wake, woken) = mpsc::channel();
            let handle = NonNull::new(handle as *mut ffi::mpv_handle).unwrap();
            let on_update = Box::new(move || {
                let _ = wake.send(());
            });
            let mut renderer =
                OpenGlRenderer::create(handle, ClientRenderApi::OpenGl, on_update).unwrap();
            ready.send(()).unwrap();
            let side = SIDE as c_int;
            while !stop.load(Ordering::SeqCst) {
                if woken.recv_timeout(Duration::from_millis(20)).is_err() || !renderer.update() {
                    continue;
                }
                // libmpv leaves the window's own framebuffer bound.
                unsafe { glBindFramebuffer(GL_FRAMEBUFFER, framebuffer) };
                renderer.draw(side, side).unwrap();
                let mut pixels = vec![0_u8; SIDE * SIDE * 4];
                unsafe {
                    glBindFramebuffer(GL_FRAMEBUFFER, framebuffer);
                    let to = pixels.as_mut_ptr().cast();
                    glReadPixels(0, 0, side, side, GL_RGBA, GL_UNSIGNED_BYTE, to);
                }
                renderer.report_swap();
                // OpenGL counts its rows from the bottom.
                let pixels = pixels.chunks(SIDE * 4).rev().flatten().copied().collect();
                *shown.lock().unwrap() = Picture {
                    width: SIDE,
                    height: SIDE,
                    stride: SIDE * 4,
                    pixels,
                };
            }
            drop(renderer);
            unsafe {
                CGLSetCurrentContext(ptr::null_mut());
                CGLDestroyContext(context);
                CGLDestroyPixelFormat(format);
            }
        })
    };
    let _rendering = Rendering {
        stop,
        thread: Some(thread),
    };
    is_ready.recv().unwrap();
    mpv.load_file(&clip).expect("load the phone clip");

    // Where the white half of the stored picture is, and the size of a screenshot.
    for (turn, white, black, size) in [
        (0, 0, 1, (36, 64)),
        (90, 3, 2, (64, 36)),
        (180, 1, 0, (36, 64)),
        (270, 2, 3, (64, 36)),
    ] {
        mpv.set_video_rotation(turn).unwrap();
        let portrait = size.0 < size.1;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let picture = shown.lock().unwrap().clone();
            if picture.width > 0 {
                let sides = picture.sides();
                let bars = if portrait {
                    picture.mean(0..15, 0..100) + picture.mean(85..100, 0..100)
                } else {
                    picture.mean(0..100, 0..15) + picture.mean(0..100, 85..100)
                };
                if sides[white] > 200.0 && sides[black] < 40.0 && bars < 20.0 {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "turned by {turn}: top, bottom, left, right {sides:.0?}, bars {bars:.0}"
                );
            }
            assert!(Instant::now() < deadline, "nothing was drawn");
            std::thread::sleep(Duration::from_millis(20));
        }

        let request = 1000 + turn as u64;
        mpv.screenshot_raw_async_with_userdata(false, request)
            .unwrap();
        let frame = loop {
            let mut events = mpv.take_lifecycle_events().into_iter();
            let frame = events.find_map(|event| match event {
                MpvEvent::ScreenshotRawReply { request_id, frame } if request_id == request => {
                    Some(frame)
                }
                _ => None,
            });
            if let Some(frame) = frame {
                break frame;
            }
            assert!(Instant::now() < deadline, "no screenshot at {turn}");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!((frame.width, frame.height), size, "turned by {turn}");
        let sides = Picture {
            width: frame.width as usize,
            height: frame.height as usize,
            stride: frame.stride,
            pixels: frame.bgr0,
        }
        .sides();
        assert!(
            sides[white] > 200.0 && sides[black] < 40.0,
            "a screenshot turned by {turn}: top, bottom, left, right {sides:.0?}"
        );
    }
}
