//! A service that takes a question and says nothing (#1685).
use super::*;
use std::net::TcpListener;
use std::sync::Condvar;

/// Longer than any answer here takes on a busy machine, and shorter than a request may last.
const SOON: Duration = Duration::from_secs(4);

struct Service {
    base: String,
    asked: mpsc::Receiver<String>,
    speaks: Arc<(Mutex<bool>, Condvar)>,
}

impl Service {
    /// It answers nothing about `silent` until [`Service::speak`].
    fn silent_about(silent: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (ask, asked) = mpsc::channel();
        let speaks = Arc::new((Mutex::new(false), Condvar::new()));
        let spoken = Arc::clone(&speaks);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (ask, spoken) = (ask.clone(), Arc::clone(&spoken));
                std::thread::spawn(move || answer(stream, silent, &ask, &spoken));
            }
        });
        Self {
            base,
            asked,
            speaks,
        }
    }

    fn speak(&self) {
        *self.speaks.0.lock().unwrap() = true;
        self.speaks.1.notify_all();
    }

    fn wait_for(&self, question: &str, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        loop {
            match self
                .asked
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(asked) if asked == question => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }
}

fn answer(
    mut stream: TcpStream,
    silent: &str,
    ask: &mpsc::Sender<String>,
    spoken: &(Mutex<bool>, Condvar),
) {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, length)| length.trim().parse().unwrap());
    let _ = stream.read_exact(&mut vec![0; length]);
    let mut words = head.split(' ');
    let (method, path) = (words.next().unwrap(), words.next().unwrap());
    let _ = ask.send(format!("{method} {path}"));
    if path == silent {
        let speaks = spoken.0.lock().unwrap();
        drop(spoken.1.wait_while(speaks, |speaks| !*speaks).unwrap());
    }
    let (status, body) = if path.starts_with("/ws/") {
        (404, "")
    } else {
        (
            200,
            r#"{"id":7,"job_token":"tok","status":"completed","progress":100}"#,
        )
    };
    // The first answer about the job says that it goes on, or there would be nothing to cancel.
    let body = if path == "/jobs/upload" {
        body.replace("completed", "separating")
    } else {
        body.to_owned()
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn hears_of_a_cancel_while_silent_about(silent: &'static str) {
    let service = Service::silent_about(silent);
    let (_dir, media, cache, key) = fixture();
    let config = KaraokeServiceConfig::new(Some(&service.base), None);
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let job = scope.spawn(|| {
            let request = KaraokeJobRequest {
                media: &media,
                title: None,
                config: &config,
                cache: &cache,
                cache_key: &key,
                allow_network: true,
                ffmpeg: None,
            };
            run_job(&request, &UreqKaraokeTransport, &cancel, &|_| {}, &|_| {})
        });
        assert!(service.wait_for(&format!("GET {silent}"), Duration::from_secs(40)));
        cancel.store(true, Ordering::Release);
        let told = service.wait_for("POST /jobs/7/cancel", SOON);
        // Now it says that the song is done. Nobody wants to know any more.
        service.speak();
        assert_eq!(job.join().unwrap(), Err(KaraokeFailure::Cancelled));
        assert!(told, "the service has not heard of the cancel");
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(cache.read(&key).is_none());
    assert!(
        !service.wait_for("GET /share/tok/karaoke.mp3", Duration::ZERO),
        "an answer that came too late was followed"
    );
}

#[test]
fn a_service_that_is_silent_about_the_status_hears_of_a_cancel() {
    hears_of_a_cancel_while_silent_about("/jobs/7/status");
}

#[test]
fn a_service_that_is_silent_about_live_progress_hears_of_a_cancel() {
    hears_of_a_cancel_while_silent_about("/ws/7");
}

#[test]
fn a_question_that_gets_no_thread_of_its_own_is_asked_all_the_same() {
    let cancel = AtomicBool::new(false);
    assert_eq!(while_wanted(&cancel, |_| false, || Ok(7)), Ok(7));
    let refused = || Err::<u8, _>(TransportError::Timeout);
    let answer = while_wanted(&cancel, |_| false, refused);
    assert_eq!(answer, Err(TransportError::Timeout));
}

#[test]
fn an_answer_that_meets_a_cancel_does_not_count() {
    let cancel = AtomicBool::new(true);
    for own_thread in [true, false] {
        let start = |ask: Box<dyn FnOnce() + Send>| own_thread && on_its_own_thread(ask);
        let answer = while_wanted(&cancel, start, || Ok(7));
        assert_eq!(answer, Err(TransportError::Cancelled), "{own_thread}");
    }
}
