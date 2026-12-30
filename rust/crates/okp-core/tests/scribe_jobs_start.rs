//! When the player began to ask Scribe is one time for the whole process, so this has a process of
//! its own.

use okp_core::scribe_jobs::ScribeJobs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const VIDEO: &str = "https://www.youtube.com/watch?v=fixture0001";
const SERVER: &str = "https://scribe.example.test";

/// Scribe says of an old job that it is not done, and the clock comes to the next second before the
/// player looks which jobs it has to ask about.
#[test]
fn a_job_that_was_just_asked_about_is_not_due_in_the_next_second() {
    let folder = tempfile::tempdir().unwrap();
    let jobs = ScribeJobs::new(folder.path());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let old = now.as_secs() - 8 * 24 * 60 * 60;
    let list = format!(
        r#"[{{"video":"{VIDEO}","server":"{SERVER}","job":5,"state":"waiting","sent":{old}}}]"#
    );
    std::fs::write(folder.path().join("scribe-jobs.json"), list).unwrap();
    let job = jobs.waiting().pop().unwrap();
    jobs.unfinished(&job).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    assert!(jobs.waiting()[0].is_silent());
    assert!(jobs.due().is_empty(), "it has just answered");
}
