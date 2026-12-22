//! Persistent local YouTube EJS challenge solver broker (`#1316`).
//!
//! Hosts up to two permissionless `Deno` solver worker slots (foreground and
//! lazy background) speaking a nonce-framed protocol over pipes, serving
//! `/solve` over a private `0600` Unix domain socket with `curl --config`
//! authentication (no token in `argv` or child env, no loopback TCP listener).
//!
//! Hardened isolation rules:
//! - Private sessions, ad-hoc cookies, external cookies, and session PO tokens
//!   never start or use `EjsBroker`.
//! - Public non-Private opens may use a bounded disk cache (`<cache>/yt-ejs`),
//!   while connected-account non-Private opens use a separate broker with an
//!   isolated disk cache (`<cache>/yt-ejs-account`, wiped on sign-out/Private)
//!   and never share caches or processes with public or Private opens.
//! - Player/solver JS executes inside a nested Web Worker (`type: "module"`)
//!   that deletes `globalThis.Deno`, silences `console.*`, and recycles every
//!   32 solves; the outer isolate holds a per-worker secret nonce for stdout
//!   framing so player output cannot desynchronize protocol replies.
//! - Launch never contacts YouTube or spawns `EjsBroker` from `set_cache_dir`.

#[cfg(unix)]
mod imp {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::ffi::OsString;
    use std::fs::{self, Permissions};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak, mpsc};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime};

    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};
    use tempfile::TempDir;
    use uuid::Uuid;

    use crate::sha256sums::sha256_hex;

    const MAX_HEADER_BYTES: usize = 16 * 1024;
    const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
    const MAX_PLAYER_BYTES: usize = 10 * 1024 * 1024;
    const MAX_PREPROCESSED_BYTES: usize = 12 * 1024 * 1024;
    const MAX_SOLVER_GLUE_BYTES: usize = 8192;
    const MAX_DISK_CACHE_FILES: usize = 2;
    const MAX_DISK_CACHE_TOTAL_BYTES: u64 = 12 * 1024 * 1024;
    const MAX_RAM_CACHE_ENTRIES: usize = 2;
    const MAX_ACTIVE_CONNS: usize = 4;
    const MAX_STRAY_STDOUT_LINES: usize = 64;
    const INNER_WORKER_MAX_SOLVES: u64 = 32;

    const DENO_VERSION_TIMEOUT: Duration = Duration::from_secs(15);
    const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(20);
    const LIVE_INIT_WAIT_CAP: Duration = Duration::from_secs(2);
    const WORKER_SOLVE_TIMEOUT: Duration = Duration::from_secs(20);
    const IN_FLIGHT_WAIT_CAP: Duration = Duration::from_secs(4);
    const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(25);
    const STALE_TMP_AGE: Duration = Duration::from_secs(60);

    const JSC_MARKER: &str = "console.log(JSON.stringify(jsc.default(";
    const JSC_SUFFIX: &str = ")))";
    const WORKER_FRAME_PREFIX: &str = "OKP_EJS_FRAME:";

    /// Execution priority lane for concurrent solves.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum WorkerPriority {
        Foreground,
        Background,
    }

    /// Direct in-process JS challenge request (`n` or `sig`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct EjsDirectRequest {
        pub kind: String,
        pub challenges: Vec<String>,
    }

    /// Solved challenge outputs keyed by challenge string.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct EjsDirectResult {
        pub n: HashMap<String, String>,
        pub sig: HashMap<String, String>,
    }

    /// Persistent local EJS challenge solver broker + UDS shim.
    pub struct EjsBroker {
        inner: Arc<BrokerInner>,
        init_thread: Mutex<Option<thread::JoinHandle<()>>>,
        accept_thread: Mutex<Option<thread::JoinHandle<()>>>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum WorkerInitState {
        Initializing,
        Ready,
        Failed,
    }

    struct WorkerSlot {
        label: &'static str,
        pgid: Arc<AtomicI32>,
        worker: Mutex<Option<EjsWorker>>,
    }

    impl WorkerSlot {
        fn new(label: &'static str) -> Self {
            Self {
                label,
                pgid: Arc::new(AtomicI32::new(0)),
                worker: Mutex::new(None),
            }
        }

        fn kill_pgid_lockless(&self) {
            kill_pgid_atomic(&self.pgid);
        }

        fn drain_and_kill(&self) {
            self.kill_pgid_lockless();
            let worker = self
                .worker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(mut w) = worker {
                w.kill_and_wait();
            }
        }
    }

    struct BrokerInner {
        sock_path: PathBuf,
        curl_cfg_path: PathBuf,
        shim_tmp_dir: PathBuf,
        token: String,
        shim_path: PathBuf,
        deno_exe: PathBuf,
        worker_js_path: PathBuf,
        deno_dir: PathBuf,
        version_file_path: PathBuf,
        solver_hash: String,
        expected_lib: String,
        expected_core: String,
        worker_nonce: String,
        cache_dir: Option<PathBuf>,
        stopped: AtomicBool,
        init_pgid: Arc<AtomicI32>,
        active_conns: AtomicUsize,
        worker_init: Mutex<WorkerInitState>,
        worker_init_cv: Condvar,
        fg_slot: WorkerSlot,
        bg_slot: WorkerSlot,
        ram_cache: Mutex<VecDeque<(String, String)>>,
        in_flight_compiles: Mutex<HashSet<String>>,
        in_flight_condvar: Condvar,
        _work_dir: TempDir,
    }

    struct EjsWorker {
        child: Child,
        pgid: Arc<AtomicI32>,
        stdin: ChildStdin,
        stdout_rx: mpsc::Receiver<io::Result<String>>,
        nonce: String,
        next_req_id: u64,
        loaded_keys: VecDeque<String>,
    }

    #[derive(Debug, Deserialize)]
    struct EjsInput {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        player: Option<String>,
        #[serde(default)]
        preprocessed_player: Option<String>,
        #[serde(default)]
        requests: Vec<EjsChallengeRequest>,
        #[serde(default)]
        output_preprocessed: Option<bool>,
    }

    #[derive(Debug, Deserialize, Serialize)]
    struct EjsChallengeRequest {
        #[serde(rename = "type")]
        kind: String,
        challenges: Vec<String>,
    }

    struct WorkerReq<'a> {
        op: &'static str,
        key: Option<&'a str>,
        player: Option<&'a str>,
        preprocessed_player: Option<&'a str>,
        requests: Option<&'a [EjsChallengeRequest]>,
    }

    #[derive(Debug, Serialize)]
    struct WorkerCommand<'a> {
        id: u64,
        op: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        player: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preprocessed_player: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        requests: Option<&'a [EjsChallengeRequest]>,
    }

    #[derive(Debug, Deserialize)]
    struct WorkerReply {
        ok: bool,
        #[serde(default)]
        ready: bool,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        result: Option<Value>,
    }

    fn kill_pgid_atomic(pgid: &AtomicI32) {
        let pid = pgid.swap(0, Ordering::AcqRel);
        if pid > 0 {
            // SAFETY: pgid records an owned child spawned with setpgid(0, 0).
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }

    fn kill_child_pgid(child: &mut Child, pgid: &AtomicI32) {
        let pid = child.id() as libc::pid_t;
        pgid.compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire)
            .ok();
        if pid > 0 {
            // SAFETY: child ran setpgid(0, 0) in pre_exec.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn spawn_stdout_reader(
        stdout: std::process::ChildStdout,
    ) -> mpsc::Receiver<io::Result<String>> {
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("okp-ejs-stdout".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => {
                            let _ = tx.send(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "EJS worker closed stdout",
                            )));
                            break;
                        }
                        Ok(_) => {
                            if tx.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            break;
                        }
                    }
                }
            });
        rx
    }

    fn parse_framed_reply(
        line: &str,
        expected_nonce: &str,
        expected_id: u64,
    ) -> Option<Result<WorkerReply, ()>> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let rest = trimmed.strip_prefix(WORKER_FRAME_PREFIX)?;
        let (nonce, after_nonce) = rest.split_once(':')?;
        let (id_str, payload) = after_nonce.split_once(':')?;
        if !constant_time_eq(nonce, expected_nonce) {
            return Some(Err(()));
        }
        let Ok(parsed_id) = id_str.parse::<u64>() else {
            return Some(Err(()));
        };
        if parsed_id != expected_id {
            return Some(Err(()));
        }
        match serde_json::from_str::<WorkerReply>(payload) {
            Ok(reply) => Some(Ok(reply)),
            Err(_) => Some(Err(())),
        }
    }

    impl EjsWorker {
        fn spawn(
            deno_exe: &Path,
            worker_js_path: &Path,
            deno_dir: &Path,
            nonce: &str,
            stopped: &AtomicBool,
            pgid_slot: Arc<AtomicI32>,
        ) -> Option<Self> {
            if stopped.load(Ordering::Acquire) {
                return None;
            }
            let mut command = Command::new(deno_exe);
            command
                .args([
                    "run",
                    "--no-prompt",
                    "--no-remote",
                    "--no-config",
                    &worker_js_path.to_string_lossy(),
                ])
                .env("DENO_DIR", deno_dir)
                .env("DENO_NO_UPDATE_CHECK", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // SAFETY: setpgid(0, 0) isolates Deno and any child runtime cleanly.
            unsafe {
                command.pre_exec(|| {
                    if libc::setpgid(0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = crate::process_spawn::spawn(&mut command).ok()?;
            pgid_slot.store(child.id() as libc::pid_t, Ordering::Release);
            let Some(stdin) = child.stdin.take() else {
                kill_child_pgid(&mut child, &pgid_slot);
                return None;
            };
            let Some(stdout) = child.stdout.take() else {
                kill_child_pgid(&mut child, &pgid_slot);
                return None;
            };
            let stdout_rx = spawn_stdout_reader(stdout);
            let deadline = Instant::now() + WORKER_READY_TIMEOUT;
            let mut stray_lines = 0usize;
            loop {
                if stopped.load(Ordering::Acquire) {
                    kill_child_pgid(&mut child, &pgid_slot);
                    return None;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    kill_child_pgid(&mut child, &pgid_slot);
                    return None;
                }
                match stdout_rx.recv_timeout(rem.min(Duration::from_millis(25))) {
                    Ok(Ok(line)) => match parse_framed_reply(&line, nonce, 0) {
                        Some(Ok(reply)) if reply.ok && reply.ready => {
                            if stopped.load(Ordering::Acquire) {
                                kill_child_pgid(&mut child, &pgid_slot);
                                return None;
                            }
                            return Some(Self {
                                child,
                                pgid: pgid_slot,
                                stdin,
                                stdout_rx,
                                nonce: nonce.to_owned(),
                                next_req_id: 1,
                                loaded_keys: VecDeque::new(),
                            });
                        }
                        Some(_) => {
                            kill_child_pgid(&mut child, &pgid_slot);
                            return None;
                        }
                        None => {
                            stray_lines += 1;
                            if stray_lines > MAX_STRAY_STDOUT_LINES {
                                kill_child_pgid(&mut child, &pgid_slot);
                                return None;
                            }
                        }
                    },
                    Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        kill_child_pgid(&mut child, &pgid_slot);
                        return None;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            }
        }

        fn send_cmd(
            &mut self,
            req: WorkerReq<'_>,
            stopped: &AtomicBool,
            timeout: Duration,
        ) -> io::Result<WorkerReply> {
            if stopped.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "broker stopped"));
            }
            let req_id = self.next_req_id;
            self.next_req_id = self.next_req_id.saturating_add(1);
            let cmd = WorkerCommand {
                id: req_id,
                op: req.op,
                key: req.key,
                player: req.player,
                preprocessed_player: req.preprocessed_player,
                requests: req.requests,
            };
            let mut line = serde_json::to_vec(&cmd).map_err(io::Error::other)?;
            line.push(b'\n');
            self.stdin.write_all(&line)?;
            self.stdin.flush()?;

            let deadline = Instant::now() + timeout;
            let mut stray_lines = 0usize;
            loop {
                if stopped.load(Ordering::Acquire) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "broker stopped"));
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "EJS worker solve timed out",
                    ));
                }
                match self
                    .stdout_rx
                    .recv_timeout(rem.min(Duration::from_millis(50)))
                {
                    Ok(Ok(reply_line)) => {
                        match parse_framed_reply(&reply_line, &self.nonce, req_id) {
                            Some(Ok(reply)) => return Ok(reply),
                            Some(Err(())) => {
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    "EJS worker protocol mismatch",
                                ));
                            }
                            None => {
                                stray_lines += 1;
                                if stray_lines > MAX_STRAY_STDOUT_LINES {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        "EJS worker emitted excessive noise",
                                    ));
                                }
                            }
                        }
                    }
                    Ok(Err(e)) => return Err(e),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "EJS worker closed stdout",
                        ));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            }
        }

        fn has_loaded_key(&self, key: &str) -> bool {
            self.loaded_keys.iter().any(|existing| existing == key)
        }

        fn record_loaded_key(&mut self, key: &str) {
            if let Some(pos) = self.loaded_keys.iter().position(|k| k == key) {
                self.loaded_keys.remove(pos);
            }
            self.loaded_keys.push_back(key.to_owned());
            while self.loaded_keys.len() > MAX_RAM_CACHE_ENTRIES {
                self.loaded_keys.pop_front();
            }
        }

        fn kill_and_wait(&mut self) {
            kill_child_pgid(&mut self.child, &self.pgid);
        }
    }

    impl Drop for EjsBroker {
        fn drop(&mut self) {
            self.inner.stopped.store(true, Ordering::Release);
            self.inner.worker_init_cv.notify_all();
            self.inner.in_flight_condvar.notify_all();

            // Kill child process groups without taking worker mutexes so a hung
            // solve can never block Drop (F2).
            kill_pgid_atomic(&self.inner.init_pgid);
            self.inner.fg_slot.kill_pgid_lockless();
            self.inner.bg_slot.kill_pgid_lockless();

            // Wake blocking UnixListener::accept().
            let _ = UnixStream::connect(&self.inner.sock_path);

            if let Some(handle) = self
                .init_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = handle.join();
            }
            if let Some(handle) = self
                .accept_thread
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = handle.join();
            }
            self.inner.fg_slot.drain_and_kill();
            self.inner.bg_slot.drain_and_kill();
            let _ = fs::remove_file(&self.inner.sock_path);
        }
    }

    impl EjsBroker {
        /// Compute the short content hash of bundled solver files under a
        /// managed `yt-dlp` ZipDir install, or `None` if not bundled.
        #[must_use]
        pub fn bundled_solver_hash(yt_dlp_exe: &Path) -> Option<String> {
            let (lib_path, core_path) = find_bundled_solver(yt_dlp_exe)?;
            let lib_js = fs::read(lib_path).ok()?;
            let core_js = fs::read(core_path).ok()?;
            if lib_js.is_empty() || core_js.is_empty() {
                return None;
            }
            Some(compute_solver_hash(&lib_js, &core_js))
        }

        /// Start a persistent EJS solver broker from a managed `yt-dlp` ZipDir
        /// install and `deno` executable without blocking on process start (F3).
        #[must_use]
        pub fn start(
            yt_dlp_exe: &Path,
            deno_exe: &Path,
            cache_dir: Option<&Path>,
        ) -> Option<Arc<Self>> {
            if !deno_exe.is_file() {
                return None;
            }
            let (lib_path, core_path) = find_bundled_solver(yt_dlp_exe)?;
            let lib_js = fs::read_to_string(lib_path).ok()?;
            let core_js = fs::read_to_string(core_path).ok()?;
            if lib_js.trim().is_empty() || core_js.trim().is_empty() {
                return None;
            }
            let solver_hash = compute_solver_hash(lib_js.as_bytes(), core_js.as_bytes());
            let worker_nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());

            let work_dir = tempfile::Builder::new().prefix("oe-").tempdir().ok()?;
            let _ = fs::set_permissions(work_dir.path(), Permissions::from_mode(0o700));
            let deno_dir = work_dir.path().join("deno");
            fs::create_dir_all(&deno_dir).ok()?;
            let _ = fs::set_permissions(&deno_dir, Permissions::from_mode(0o700));

            let shim_tmp_dir = work_dir.path().join("tmp");
            fs::create_dir_all(&shim_tmp_dir).ok()?;
            let _ = fs::set_permissions(&shim_tmp_dir, Permissions::from_mode(0o700));

            let worker_js_path = work_dir.path().join("worker.js");
            let worker_script = build_worker_script(&lib_js, &core_js, &worker_nonce);
            fs::write(&worker_js_path, worker_script).ok()?;
            let _ = fs::set_permissions(&worker_js_path, Permissions::from_mode(0o600));

            let shim_path = work_dir.path().join("okp-deno-shim.sh");
            fs::write(&shim_path, SHIM_SCRIPT).ok()?;
            let _ = fs::set_permissions(&shim_path, Permissions::from_mode(0o700));
            let version_file_path = work_dir.path().join("deno-version.txt");

            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let curl_cfg_path = work_dir.path().join("curl.cfg");
            let cfg_body = format!(
                "header = \"X-OKP-Token: {token}\"\n\
                 header = \"Expect:\"\n\
                 header = \"Content-Type: application/octet-stream\"\n"
            );
            fs::write(&curl_cfg_path, cfg_body).ok()?;
            let _ = fs::set_permissions(&curl_cfg_path, Permissions::from_mode(0o600));

            let sock_path = work_dir.path().join("b.sock");
            let listener = UnixListener::bind(&sock_path).ok()?;
            let _ = fs::set_permissions(&sock_path, Permissions::from_mode(0o600));

            let scoped_cache_dir = cache_dir
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(Path::to_path_buf);

            let inner = Arc::new(BrokerInner {
                sock_path,
                curl_cfg_path,
                shim_tmp_dir,
                token,
                shim_path,
                deno_exe: deno_exe.to_path_buf(),
                worker_js_path,
                deno_dir,
                version_file_path,
                solver_hash,
                expected_lib: lib_js.trim().to_owned(),
                expected_core: core_js.trim().to_owned(),
                worker_nonce,
                cache_dir: scoped_cache_dir,
                stopped: AtomicBool::new(false),
                init_pgid: Arc::new(AtomicI32::new(0)),
                active_conns: AtomicUsize::new(0),
                worker_init: Mutex::new(WorkerInitState::Initializing),
                worker_init_cv: Condvar::new(),
                fg_slot: WorkerSlot::new("fg"),
                bg_slot: WorkerSlot::new("bg"),
                ram_cache: Mutex::new(VecDeque::with_capacity(MAX_RAM_CACHE_ENTRIES)),
                in_flight_compiles: Mutex::new(HashSet::new()),
                in_flight_condvar: Condvar::new(),
                _work_dir: work_dir,
            });

            let weak_init = Arc::downgrade(&inner);
            let init_handle = thread::Builder::new()
                .name("okp-ejs-init".to_owned())
                .spawn(move || init_worker_background(weak_init))
                .ok()?;

            let weak_inner = Arc::downgrade(&inner);
            let accept_handle = thread::Builder::new()
                .name("okp-ejs-broker".to_owned())
                .spawn(move || run_accept_loop(listener, weak_inner))
                .ok()?;

            Some(Arc::new(Self {
                inner,
                init_thread: Mutex::new(Some(init_handle)),
                accept_thread: Mutex::new(Some(accept_handle)),
            }))
        }

        /// Executable path of the shell shim replacing `deno` in `--js-runtimes`.
        #[must_use]
        pub fn shim_path(&self) -> &Path {
            &self.inner.shim_path
        }

        /// Environment variables handed to `yt-dlp` so its Deno shim talks to
        /// this broker over the private Unix domain socket with `--config`.
        #[must_use]
        pub fn env_vars(
            &self,
            allow_disk_write: bool,
            is_foreground: bool,
        ) -> Vec<(String, OsString)> {
            vec![
                (
                    "OKP_EJS_SOCK".to_owned(),
                    self.inner.sock_path.as_os_str().to_owned(),
                ),
                (
                    "OKP_EJS_CURL_CFG".to_owned(),
                    self.inner.curl_cfg_path.as_os_str().to_owned(),
                ),
                (
                    "OKP_EJS_TMP".to_owned(),
                    self.inner.shim_tmp_dir.as_os_str().to_owned(),
                ),
                (
                    "OKP_REAL_DENO".to_owned(),
                    self.inner.deno_exe.as_os_str().to_owned(),
                ),
                (
                    "OKP_EJS_CACHE_WRITE".to_owned(),
                    OsString::from(if allow_disk_write && self.inner.cache_dir.is_some() {
                        "1"
                    } else {
                        "0"
                    }),
                ),
                (
                    "OKP_EJS_PRIORITY".to_owned(),
                    OsString::from(if is_foreground { "fg" } else { "bg" }),
                ),
                (
                    "OKP_EJS_VER_FILE".to_owned(),
                    self.inner.version_file_path.as_os_str().to_owned(),
                ),
            ]
        }

        /// Path to the private Unix domain socket.
        #[must_use]
        pub fn sock_path(&self) -> &Path {
            &self.inner.sock_path
        }

        /// Short hash of the active bundled solver files.
        #[must_use]
        pub fn solver_hash(&self) -> &str {
            &self.inner.solver_hash
        }

        /// True once background worker initialization failed permanently for
        /// this tool pair.
        #[must_use]
        pub fn is_failed(&self) -> bool {
            *self
                .inner
                .worker_init
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                == WorkerInitState::Failed
        }

        /// Path to the real `deno` executable used when fallback is needed.
        #[must_use]
        pub fn real_deno_path(&self) -> &Path {
            &self.inner.deno_exe
        }

        /// True if `player_key` already has a preprocessed solver entry in RAM or disk cache.
        #[must_use]
        pub fn has_cached_player(&self, player_key: &str) -> bool {
            let scoped = self.inner.scoped_direct_key(player_key);
            self.inner.has_ram_or_disk(&scoped)
        }

        /// Solve `n`/`sig` challenges directly using the persistent inner worker and
        /// preprocessed-player cache without shelling out to `yt-dlp`.
        pub fn solve_direct_by_key(
            &self,
            player_key: &str,
            player_js: Option<&str>,
            requests: &[EjsDirectRequest],
            allow_disk_write: bool,
            priority: WorkerPriority,
        ) -> Result<EjsDirectResult, String> {
            if self.inner.stopped.load(Ordering::Acquire) {
                return Err("broker stopped".to_owned());
            }
            if requests.is_empty() {
                return Ok(EjsDirectResult::default());
            }
            let reqs = build_direct_requests(requests)?;
            let scoped = self.inner.scoped_direct_key(player_key);
            if let Some(pp) = self.inner.lookup_cached(&scoped) {
                let val = self
                    .inner
                    .solve_using_cached_key(&scoped, &pp, &reqs, priority)
                    .map_err(|(_, msg)| msg)?;
                return extract_direct_result(&reqs, &val);
            }
            let Some(player) = player_js else {
                return Err("cached player miss".to_owned());
            };
            if player.is_empty() || player.len() > MAX_PLAYER_BYTES {
                return Err("invalid player size".to_owned());
            }
            let ready = self
                .inner
                .ensure_preprocessed(&scoped, player, &reqs, allow_disk_write, priority)
                .map_err(|(_, msg)| msg)?;
            let val = match ready {
                PreprocessedReady::SolvedNow(val) => val,
                PreprocessedReady::Cached(pp) => self
                    .inner
                    .solve_using_cached_key(&scoped, &pp, &reqs, priority)
                    .map_err(|(_, msg)| msg)?,
            };
            extract_direct_result(&reqs, &val)
        }

        /// Safely clear cached solver artifacts inside a dedicated broker cache directory.
        pub fn clear_disk_cache(dir: &Path) {
            clear_disk_cache_dir(dir);
        }

        /// Test helper: block until background worker init finishes and return readiness.
        #[cfg(test)]
        pub(crate) fn wait_worker_ready_for_test(&self) -> bool {
            self.inner
                .wait_for_worker_init(DENO_VERSION_TIMEOUT + WORKER_READY_TIMEOUT)
                .is_ok()
        }

        /// Test helper invoking the core solve path directly.
        #[cfg(test)]
        pub(crate) fn solve_script_for_test(
            &self,
            script: &str,
            allow_disk_write: bool,
            priority: WorkerPriority,
        ) -> Result<String, (u16, String)> {
            self.inner
                .solve_script(script.as_bytes(), allow_disk_write, priority)
        }

        /// Test helper exposing the per-broker socket token.
        #[cfg(test)]
        pub(crate) fn token_for_test(&self) -> &str {
            &self.inner.token
        }
    }

    fn compute_solver_hash(lib_bytes: &[u8], core_bytes: &[u8]) -> String {
        let mut hash_input = Vec::with_capacity(lib_bytes.len() + core_bytes.len() + 1);
        hash_input.extend_from_slice(lib_bytes);
        hash_input.push(0);
        hash_input.extend_from_slice(core_bytes);
        sha256_hex(&hash_input).chars().take(16).collect::<String>()
    }

    fn init_worker_background(weak: Weak<BrokerInner>) {
        let Some(inner) = weak.upgrade() else {
            return;
        };
        if !inner.stopped.load(Ordering::Acquire)
            && let Some(ver) = capture_deno_version(
                &inner.deno_exe,
                &inner.deno_dir,
                &inner.stopped,
                &inner.init_pgid,
            )
            && let Some(parent) = inner.version_file_path.parent()
            && let Ok(mut tmp) = tempfile::Builder::new()
                .prefix(".deno-ver-")
                .tempfile_in(parent)
            && tmp.write_all(format!("{ver}\n").as_bytes()).is_ok()
        {
            let _ = fs::set_permissions(tmp.path(), Permissions::from_mode(0o600));
            let _ = tmp.persist(&inner.version_file_path);
        }
        let spawned = if inner.stopped.load(Ordering::Acquire) {
            None
        } else {
            EjsWorker::spawn(
                &inner.deno_exe,
                &inner.worker_js_path,
                &inner.deno_dir,
                &inner.worker_nonce,
                &inner.stopped,
                Arc::clone(&inner.fg_slot.pgid),
            )
        };
        match spawned {
            Some(mut worker) => {
                if inner.stopped.load(Ordering::Acquire) {
                    worker.kill_and_wait();
                    *inner
                        .worker_init
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = WorkerInitState::Failed;
                } else {
                    *inner
                        .fg_slot
                        .worker
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(worker);
                    *inner
                        .worker_init
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = WorkerInitState::Ready;
                }
            }
            None => {
                *inner
                    .worker_init
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = WorkerInitState::Failed;
            }
        }
        inner.worker_init_cv.notify_all();
    }

    fn find_bundled_solver(yt_dlp_exe: &Path) -> Option<(PathBuf, PathBuf)> {
        let mut candidates = Vec::with_capacity(2);
        if let Some(parent) = yt_dlp_exe.parent() {
            candidates.push(parent.to_path_buf());
        }
        if let Ok(canon) = yt_dlp_exe.canonicalize()
            && let Some(parent) = canon.parent()
            && !candidates.iter().any(|existing| existing == parent)
        {
            candidates.push(parent.to_path_buf());
        }
        for root in candidates {
            let solver_dir = root
                .join("_internal")
                .join("yt_dlp_ejs")
                .join("yt")
                .join("solver");
            let lib = solver_dir.join("lib.min.js");
            let core = solver_dir.join("core.min.js");
            if lib.is_file() && core.is_file() {
                return Some((lib, core));
            }
        }
        None
    }

    fn capture_deno_version(
        deno_exe: &Path,
        deno_dir: &Path,
        stopped: &AtomicBool,
        pgid_slot: &AtomicI32,
    ) -> Option<String> {
        if stopped.load(Ordering::Acquire) {
            return None;
        }
        let mut cmd = Command::new(deno_exe);
        cmd.arg("--version")
            .env("DENO_DIR", deno_dir)
            .env("DENO_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: isolate child process group for prompt abort on Drop.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = crate::process_spawn::spawn(&mut cmd).ok()?;
        pgid_slot.store(child.id() as libc::pid_t, Ordering::Release);
        let deadline = Instant::now() + DENO_VERSION_TIMEOUT;
        loop {
            if stopped.load(Ordering::Acquire) {
                kill_child_pgid(&mut child, pgid_slot);
                return None;
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    pgid_slot.store(0, Ordering::Release);
                    let mut out = String::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.read_to_string(&mut out);
                    }
                    let trimmed = out.trim_end_matches(['\r', '\n']).to_owned();
                    return (!trimmed.is_empty()).then_some(trimmed);
                }
                Ok(Some(_)) | Err(_) => {
                    pgid_slot.store(0, Ordering::Release);
                    return None;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        kill_child_pgid(&mut child, pgid_slot);
                        return None;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    fn build_worker_script(lib_js: &str, core_js: &str, nonce: &str) -> String {
        let inner_source = format!(
            "delete globalThis.Deno;\n\
             Object.defineProperty(globalThis, \"Deno\", {{ value: undefined, writable: false, configurable: false }});\n\
             const _okpNoop = () => {{}};\n\
             for (const _k of [\"log\", \"info\", \"warn\", \"debug\", \"error\"]) {{\n\
               try {{ console[_k] = _okpNoop; }} catch {{}}\n\
             }}\n\
             {lib_js}\n;\n\
             if (typeof globalThis.lib === \"undefined\" && typeof lib === \"object\" && lib !== null) {{\n\
               globalThis.lib = lib;\n\
             }}\n\
             const _okpLibBag = (globalThis.lib && typeof globalThis.lib.lib === \"object\" && globalThis.lib.lib !== null)\n\
               ? globalThis.lib.lib\n\
               : globalThis.lib;\n\
             if (typeof _okpLibBag === \"object\" && _okpLibBag !== null) {{\n\
               Object.assign(globalThis, _okpLibBag);\n\
             }}\n\
             if (typeof globalThis.require !== \"function\") {{\n\
               globalThis.require = function(name) {{\n\
                 const bag = (globalThis.lib && typeof globalThis.lib.lib === \"object\" && globalThis.lib.lib !== null)\n\
                   ? globalThis.lib.lib\n\
                   : globalThis.lib;\n\
                 if (bag && Object.prototype.hasOwnProperty.call(bag, name)) {{\n\
                   return bag[name];\n\
                 }}\n\
                 throw new Error(\"Unsupported require: \" + name);\n\
               }};\n\
             }}\n\
             if (typeof globalThis.structuredClone !== \"function\") {{\n\
               globalThis.structuredClone = function(x) {{ return JSON.parse(JSON.stringify(x)); }};\n\
             }}\n\
             {core_js}\n;\n\
             if (typeof globalThis.jsc === \"undefined\" && typeof jsc !== \"undefined\") {{\n\
               globalThis.jsc = jsc;\n\
             }}\n\
             {INNER_WORKER_JS}"
        );
        let inner_json = serde_json::to_string(&inner_source).unwrap_or_else(|_| "\"\"".to_owned());
        let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_owned());
        OUTER_WORKER_JS_TEMPLATE
            .replace("__OKP_INNER_SOURCE_JSON__", &inner_json)
            .replace("__OKP_NONCE_JSON__", &nonce_json)
            .replace(
                "__OKP_RECYCLE_LIMIT__",
                &INNER_WORKER_MAX_SOLVES.to_string(),
            )
    }

    const INNER_WORKER_JS: &str = r#"const _solver =
  typeof globalThis.jsc === "function"
    ? globalThis.jsc
    : globalThis.jsc && typeof globalThis.jsc.default === "function"
      ? globalThis.jsc.default
      : null;
const _ppCache = new Map();
function _remember(key, pp) {
  if (_ppCache.has(key)) _ppCache.delete(key);
  _ppCache.set(key, pp);
  while (_ppCache.size > 2) {
    const oldest = _ppCache.keys().next().value;
    _ppCache.delete(oldest);
  }
}
self.onmessage = (ev) => {
  const msg = ev.data;
  const id = msg && typeof msg.id === "number" ? msg.id : -1;
  try {
    if (!_solver) {
      throw new Error("jsc solver entry point missing");
    }
    if (msg.op === "preprocess") {
      const out = _solver({
        type: "player",
        player: msg.player,
        requests: msg.requests || [],
        output_preprocessed: true,
      });
      if (out && typeof out.preprocessed_player === "string" && msg.key) {
        _remember(msg.key, out.preprocessed_player);
      }
      self.postMessage({ id, ok: true, result: out });
    } else if (msg.op === "load_preprocessed") {
      if (msg.key && typeof msg.preprocessed_player === "string") {
        _remember(msg.key, msg.preprocessed_player);
      }
      self.postMessage({ id, ok: true });
    } else if (msg.op === "solve_cached") {
      const cached = msg.key ? _ppCache.get(msg.key) : undefined;
      if (typeof cached !== "string") {
        self.postMessage({ id, ok: false, error: "cache_miss" });
      } else {
        _remember(msg.key, cached);
        const out = _solver({
          type: "preprocessed",
          preprocessed_player: cached,
          requests: msg.requests || [],
        });
        self.postMessage({ id, ok: true, result: out });
      }
    } else {
      self.postMessage({ id, ok: false, error: "unknown_op" });
    }
  } catch (err) {
    self.postMessage({ id, ok: false, error: String(err && err.stack ? err.stack : err) });
  }
};
"#;

    const OUTER_WORKER_JS_TEMPLATE: &str = r#"(async function _okpWorkerMain() {
  const NONCE = __OKP_NONCE_JSON__;
  const INNER_SOURCE = __OKP_INNER_SOURCE_JSON__;
  const RECYCLE_AFTER = __OKP_RECYCLE_LIMIT__;

  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  const bytes = encoder.encode(INNER_SOURCE);
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  const INNER_URL = "data:application/javascript;base64," + btoa(bin);

  async function writeFrame(id, obj) {
    const line = "OKP_EJS_FRAME:" + NONCE + ":" + String(id) + ":" + JSON.stringify(obj) + "\n";
    const chunk = encoder.encode(line);
    let offset = 0;
    while (offset < chunk.length) {
      offset += await Deno.stdout.write(chunk.subarray(offset));
    }
  }

  let inner = null;
  let solvesInWorker = 0;
  let pendingResolve = null;
  let pendingReject = null;

  function dropInner() {
    if (inner !== null) {
      try { inner.terminate(); } catch {}
      inner = null;
    }
    solvesInWorker = 0;
  }

  function ensureInner() {
    if (inner !== null) return inner;
    const w = new Worker(INNER_URL, { type: "module" });
    w.onmessage = (ev) => {
      const fn = pendingResolve;
      pendingResolve = null;
      pendingReject = null;
      if (fn) fn(ev.data);
    };
    w.onerror = (ev) => {
      const fn = pendingReject;
      pendingResolve = null;
      pendingReject = null;
      dropInner();
      if (fn) fn(new Error(ev && ev.message ? ev.message : "inner worker error"));
    };
    inner = w;
    solvesInWorker = 0;
    return w;
  }

  function callInner(msg) {
    return new Promise((resolve, reject) => {
      const w = ensureInner();
      pendingResolve = resolve;
      pendingReject = reject;
      w.postMessage(msg);
    });
  }

  // Probe inner worker boot once so initial `ready` guarantees it works.
  await callInner({ id: 0, op: "load_preprocessed" });
  await writeFrame(0, { ok: true, ready: true });

  let buf = new Uint8Array(64 * 1024);
  let len = 0;
  function appendChunk(chunk) {
    if (len + chunk.length > buf.length) {
      let nextCap = buf.length * 2;
      while (nextCap < len + chunk.length) nextCap *= 2;
      const next = new Uint8Array(nextCap);
      next.set(buf.subarray(0, len));
      buf = next;
    }
    buf.set(chunk, len);
    len += chunk.length;
  }

  async function handleLine(lineStr) {
    if (!lineStr) return;
    let id = 0;
    let resp;
    try {
      const msg = JSON.parse(lineStr);
      id = typeof msg.id === "number" ? msg.id : 0;
      const reply = await callInner(msg);
      if (reply && reply.id === id) {
        resp = { ok: !!reply.ok, error: reply.error, result: reply.result };
      } else {
        dropInner();
        resp = { ok: false, error: "inner_reply_id_mismatch" };
      }
      solvesInWorker += 1;
      if (solvesInWorker >= RECYCLE_AFTER || !resp.ok) {
        dropInner();
      }
    } catch (err) {
      dropInner();
      resp = { ok: false, error: String(err && err.stack ? err.stack : err) };
    }
    await writeFrame(id, resp);
  }

  const reader = Deno.stdin.readable.getReader();
  while (true) {
    let nl = buf.subarray(0, len).indexOf(10);
    while (nl !== -1) {
      const lineBytes = buf.slice(0, nl);
      buf.copyWithin(0, nl + 1, len);
      len -= nl + 1;
      await handleLine(decoder.decode(lineBytes).trim());
      nl = buf.subarray(0, len).indexOf(10);
    }
    const { value, done } = await reader.read();
    if (done) {
      if (len > 0) {
        await handleLine(decoder.decode(buf.subarray(0, len)).trim());
      }
      break;
    }
    if (value && value.length > 0) {
      appendChunk(value);
    }
  }
  dropInner();
})().catch((err) => {
  const bytes = new TextEncoder().encode(JSON.stringify({ ok: false, error: String(err) }) + "\n");
  Deno.stdout.writeSync(bytes);
  Deno.exit(1);
});
"#;

    const SHIM_SCRIPT: &str = r#"#!/bin/sh
if [ "$#" -eq 1 ] && [ "$1" = "--version" ] && [ -n "${OKP_EJS_VER_FILE:-}" ] && [ -r "$OKP_EJS_VER_FILE" ]; then
  cat "$OKP_EJS_VER_FILE"
  exit 0
fi
HAS_RUN=0
for arg in "$@"; do
  if [ "$arg" = "run" ]; then
    HAS_RUN=1
    break
  fi
done
if [ "$HAS_RUN" -eq 1 ] && [ -n "${OKP_EJS_SOCK:-}" ] && [ -n "${OKP_EJS_CURL_CFG:-}" ] && [ -n "${OKP_EJS_TMP:-}" ] && [ -d "$OKP_EJS_TMP" ] && [ -n "${OKP_REAL_DENO:-}" ]; then
  TMP_IN=$(mktemp "$OKP_EJS_TMP/in.XXXXXX") || exec "$OKP_REAL_DENO" "$@"
  TMP_OUT=$(mktemp "$OKP_EJS_TMP/out.XXXXXX") || { rm -f "$TMP_IN"; exec "$OKP_REAL_DENO" "$@"; }
  trap 'rm -f "$TMP_IN" "$TMP_OUT"' EXIT HUP INT TERM
  cat > "$TMP_IN"
  if command -v curl >/dev/null 2>&1; then
    STATUS=$(curl -sS --max-time 25 --connect-timeout 2 \
      --unix-socket "$OKP_EJS_SOCK" \
      --config "$OKP_EJS_CURL_CFG" \
      -o "$TMP_OUT" -w '%{http_code}' \
      -H "X-OKP-Cache-Write: ${OKP_EJS_CACHE_WRITE:-0}" \
      -H "X-OKP-Priority: ${OKP_EJS_PRIORITY:-fg}" \
      --data-binary "@$TMP_IN" \
      "http://localhost/solve" 2>/dev/null || echo 000)
    if [ "$STATUS" = "200" ]; then
      cat "$TMP_OUT"
      exit 0
    fi
  fi
  "$OKP_REAL_DENO" "$@" < "$TMP_IN"
  RC=$?
  exit "$RC"
fi
if [ -n "${OKP_REAL_DENO:-}" ]; then
  exec "$OKP_REAL_DENO" "$@"
fi
exit 127
"#;

    struct ActiveConnGuard {
        inner: Arc<BrokerInner>,
    }

    impl Drop for ActiveConnGuard {
        fn drop(&mut self) {
            self.inner.active_conns.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn run_accept_loop(listener: UnixListener, weak: Weak<BrokerInner>) {
        loop {
            let Some(inner) = weak.upgrade() else {
                break;
            };
            if inner.stopped.load(Ordering::Acquire) {
                break;
            }
            drop(inner);
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    if inner.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let prev = inner.active_conns.fetch_add(1, Ordering::AcqRel);
                    if prev >= MAX_ACTIVE_CONNS {
                        inner.active_conns.fetch_sub(1, Ordering::AcqRel);
                        write_http_response(&mut stream, 503, b"busy\n");
                        continue;
                    }
                    let guard = ActiveConnGuard {
                        inner: Arc::clone(&inner),
                    };
                    drop(inner);
                    if thread::Builder::new()
                        .name("okp-ejs-req".to_owned())
                        .spawn(move || handle_http_connection(stream, guard))
                        .is_err()
                    {
                        // Guard drops here, decrementing active_conns.
                    }
                }
                Err(err) => {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    if inner.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    drop(inner);
                    if matches!(
                        err.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        thread::sleep(Duration::from_millis(5));
                    } else {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
    }

    fn handle_http_connection(mut stream: UnixStream, guard: ActiveConnGuard) {
        let inner = &guard.inner;
        let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));
        prune_shim_tmp_dir(&inner.shim_tmp_dir);
        match read_http_post(&mut stream, &inner.token) {
            Ok(req) => {
                let allow_disk_write = req.cache_write && inner.cache_dir.is_some();
                match inner.solve_script(&req.body, allow_disk_write, req.priority) {
                    Ok(json) => write_http_response(&mut stream, 200, json.as_bytes()),
                    Err((status, msg)) => write_http_response(&mut stream, status, msg.as_bytes()),
                }
            }
            Err((status, msg)) => write_http_response(&mut stream, status, msg.as_bytes()),
        }
    }

    struct ParsedHttpPost {
        cache_write: bool,
        priority: WorkerPriority,
        body: Vec<u8>,
    }

    fn read_http_post(
        stream: &mut UnixStream,
        expected_token: &str,
    ) -> Result<ParsedHttpPost, (u16, String)> {
        let mut reader = BufReader::new(stream);
        let mut header_bytes = Vec::with_capacity(1024);
        loop {
            let mut line = Vec::new();
            let n = reader
                .read_until(b'\n', &mut line)
                .map_err(|e| (400, format!("read error: {e}")))?;
            if n == 0 {
                return Err((400, "unexpected EOF in headers".to_owned()));
            }
            if header_bytes.len() + line.len() > MAX_HEADER_BYTES {
                return Err((431, "headers too large".to_owned()));
            }
            header_bytes.extend_from_slice(&line);
            if line == b"\r\n" || line == b"\n" {
                break;
            }
        }
        let header_str = std::str::from_utf8(&header_bytes)
            .map_err(|_| (400, "invalid header utf8".to_owned()))?;
        let mut lines = header_str.split('\n');
        let request_line = lines.next().unwrap_or("").trim_end_matches('\r');
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");
        let mut content_length: Option<usize> = None;
        let mut token: Option<String> = None;
        let mut cache_write = false;
        let mut priority = WorkerPriority::Foreground;
        let mut expect_continue = false;
        for raw_line in lines {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some((name, val)) = line.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let val = val.trim();
                match name.as_str() {
                    "content-length" => {
                        content_length = val.parse::<usize>().ok();
                    }
                    "x-okp-token" => {
                        token = Some(val.to_owned());
                    }
                    "x-okp-cache-write" => {
                        cache_write = val == "1";
                    }
                    "x-okp-priority" => {
                        if val.eq_ignore_ascii_case("bg") {
                            priority = WorkerPriority::Background;
                        }
                    }
                    "expect" => {
                        expect_continue = val.eq_ignore_ascii_case("100-continue");
                    }
                    _ => {}
                }
            }
        }

        // Authenticate and route-check strictly BEFORE reading any body bytes (F6).
        if !constant_time_eq(token.as_deref().unwrap_or(""), expected_token) {
            return Err((403, "forbidden".to_owned()));
        }
        if method != "POST" {
            return Err((405, "method not allowed".to_owned()));
        }
        if path != "/solve" {
            return Err((404, "not found".to_owned()));
        }
        let len = content_length.ok_or_else(|| (411, "missing Content-Length".to_owned()))?;
        if len > MAX_BODY_BYTES {
            return Err((413, "payload too large".to_owned()));
        }
        if expect_continue {
            let _ = reader.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            let _ = reader.get_mut().flush();
        }
        let mut body = vec![0u8; len];
        reader
            .read_exact(&mut body)
            .map_err(|e| (400, format!("body read failed: {e}")))?;
        Ok(ParsedHttpPost {
            cache_write,
            priority,
            body,
        })
    }

    fn write_http_response(stream: &mut UnixStream, status: u16, body: &[u8]) {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            411 => "Length Required",
            413 => "Payload Too Large",
            422 => "Unprocessable Entity",
            431 => "Request Header Fields Too Large",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            _ => "Internal Server Error",
        };
        let header = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn constant_time_eq(left: &str, right: &str) -> bool {
        let a = left.as_bytes();
        let b = right.as_bytes();
        let mut diff = (a.len() ^ b.len()) as u8;
        for i in 0..a.len().max(b.len()) {
            let x = a.get(i).copied().unwrap_or(0);
            let y = b.get(i).copied().unwrap_or(0);
            diff |= x ^ y;
        }
        diff == 0
    }

    fn parse_jsc_request(
        script: &[u8],
        expected_lib: &str,
        expected_core: &str,
    ) -> Result<EjsInput, (u16, String)> {
        let text = std::str::from_utf8(script)
            .map_err(|_| (422, "script is not valid utf-8".to_owned()))?;
        let trimmed = text.trim_end().trim_end_matches(';').trim_end();
        let pos = trimmed
            .rfind(JSC_MARKER)
            .ok_or_else(|| (422, "missing jsc marker".to_owned()))?;
        let prefix = &trimmed[..pos];
        let after = &trimmed[pos + JSC_MARKER.len()..];
        let json_str = after
            .strip_suffix(JSC_SUFFIX)
            .ok_or_else(|| (422, "trailing script after jsc call".to_owned()))?;
        let input: EjsInput =
            serde_json::from_str(json_str).map_err(|e| (422, format!("invalid jsc json: {e}")))?;
        validate_input(&input)?;
        // F4: verify incoming yt-dlp script carries the same bundled solver as
        // this broker's loaded isolate; return 409 so the shim replays via real deno.
        if prefix.len() > expected_lib.len() + expected_core.len() + MAX_SOLVER_GLUE_BYTES
            || !prefix.contains(expected_lib)
            || !prefix.contains(expected_core)
        {
            return Err((409, "solver mismatch".to_owned()));
        }
        Ok(input)
    }

    fn validate_input(input: &EjsInput) -> Result<(), (u16, String)> {
        match input.kind.as_str() {
            "player" => {
                let player = input
                    .player
                    .as_deref()
                    .ok_or_else(|| (422, "missing player field".to_owned()))?;
                if player.is_empty() || player.len() > MAX_PLAYER_BYTES {
                    return Err((422, "invalid player size".to_owned()));
                }
                if input.preprocessed_player.is_some() {
                    return Err((422, "unexpected preprocessed_player".to_owned()));
                }
            }
            "preprocessed" => {
                let pp = input
                    .preprocessed_player
                    .as_deref()
                    .ok_or_else(|| (422, "missing preprocessed_player field".to_owned()))?;
                if pp.is_empty() || pp.len() > MAX_PREPROCESSED_BYTES {
                    return Err((422, "invalid preprocessed size".to_owned()));
                }
            }
            _ => return Err((422, "unsupported jsc type".to_owned())),
        }
        if input.requests.len() > 64 {
            return Err((422, "too many challenge requests".to_owned()));
        }
        for req in &input.requests {
            if !matches!(req.kind.as_str(), "n" | "sig") || req.challenges.len() > 256 {
                return Err((422, "unsupported challenge request".to_owned()));
            }
            if req.challenges.iter().any(|c| c.len() > 4096) {
                return Err((422, "challenge string too long".to_owned()));
            }
        }
        Ok(())
    }

    impl BrokerInner {
        fn player_key(&self, player: &str) -> String {
            format!("{}-{}", self.solver_hash, sha256_hex(player.as_bytes()))
        }

        fn scoped_direct_key(&self, player_key: &str) -> String {
            let safe = !player_key.is_empty()
                && player_key.len() <= 64
                && player_key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-');
            if safe {
                format!("{}-d-{player_key}", self.solver_hash)
            } else {
                format!(
                    "{}-d-{}",
                    self.solver_hash,
                    sha256_hex(player_key.as_bytes())
                )
            }
        }

        fn has_ram_or_disk(&self, key: &str) -> bool {
            if self.get_ram(key).is_some() {
                return true;
            }
            let Some(path) = self.disk_path(key) else {
                return false;
            };
            fs::metadata(path).is_ok_and(|meta| {
                meta.is_file() && meta.len() > 0 && meta.len() <= MAX_PREPROCESSED_BYTES as u64
            })
        }

        fn lookup_cached(&self, key: &str) -> Option<String> {
            if let Some(pp) = self.get_ram(key) {
                return Some(pp);
            }
            let pp = self.read_disk(key)?;
            self.put_ram(key, &pp);
            Some(pp)
        }

        fn preprocessed_key(&self, preprocessed: &str) -> String {
            format!(
                "{}-pp-{}",
                self.solver_hash,
                sha256_hex(preprocessed.as_bytes())
            )
        }

        fn get_ram(&self, key: &str) -> Option<String> {
            let guard = self
                .ram_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .iter()
                .find(|(existing, _)| existing == key)
                .map(|(_, pp)| pp.clone())
        }

        fn put_ram(&self, key: &str, preprocessed: &str) {
            let mut guard = self
                .ram_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(pos) = guard.iter().position(|(k, _)| k == key) {
                guard.remove(pos);
            }
            guard.push_back((key.to_owned(), preprocessed.to_owned()));
            while guard.len() > MAX_RAM_CACHE_ENTRIES {
                guard.pop_front();
            }
        }

        fn disk_path(&self, key: &str) -> Option<PathBuf> {
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            self.cache_dir
                .as_ref()
                .map(|dir| dir.join(format!("{key}.js")))
        }

        fn read_disk(&self, key: &str) -> Option<String> {
            let path = self.disk_path(key)?;
            let meta = fs::metadata(&path).ok()?;
            if !meta.is_file() || meta.len() > MAX_PREPROCESSED_BYTES as u64 {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            (!text.is_empty()).then_some(text)
        }

        fn write_disk(&self, key: &str, preprocessed: &str) {
            let Some(dest) = self.disk_path(key) else {
                return;
            };
            let Some(dir) = self.cache_dir.as_deref() else {
                return;
            };
            if preprocessed.len() > MAX_PREPROCESSED_BYTES
                || preprocessed.len() as u64 > MAX_DISK_CACHE_TOTAL_BYTES
            {
                return;
            }
            if fs::create_dir_all(dir).is_err() {
                return;
            }
            if let Ok(mut tmp) = tempfile::Builder::new()
                .prefix(".ejs-tmp-")
                .tempfile_in(dir)
                && tmp.write_all(preprocessed.as_bytes()).is_ok()
                && tmp.flush().is_ok()
            {
                let _ = fs::set_permissions(tmp.path(), Permissions::from_mode(0o600));
                let _ = tmp.persist(&dest);
            }
            prune_disk_cache(dir, Some(&dest));
        }

        fn wait_for_worker_init(&self, max_wait: Duration) -> Result<(), (u16, String)> {
            let mut guard = self
                .worker_init
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let deadline = Instant::now() + max_wait;
            while *guard == WorkerInitState::Initializing && !self.stopped.load(Ordering::Acquire) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err((503, "worker initializing".to_owned()));
                }
                let (next, _) = self
                    .worker_init_cv
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next;
            }
            if self.stopped.load(Ordering::Acquire) {
                return Err((503, "broker stopped".to_owned()));
            }
            if *guard == WorkerInitState::Failed {
                return Err((503, "worker init failed".to_owned()));
            }
            Ok(())
        }

        fn with_worker<F, T>(&self, priority: WorkerPriority, f: F) -> Result<T, (u16, String)>
        where
            F: FnOnce(&mut EjsWorker, Instant) -> Result<T, (u16, String)>,
        {
            self.wait_for_worker_init(LIVE_INIT_WAIT_CAP)?;
            let slot = match priority {
                WorkerPriority::Foreground => &self.fg_slot,
                WorkerPriority::Background => &self.bg_slot,
            };
            let _ = slot.label;
            let mut guard = slot.worker.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.is_none() {
                if self.stopped.load(Ordering::Acquire) {
                    return Err((503, "broker stopped".to_owned()));
                }
                *guard = EjsWorker::spawn(
                    &self.deno_exe,
                    &self.worker_js_path,
                    &self.deno_dir,
                    &self.worker_nonce,
                    &self.stopped,
                    Arc::clone(&slot.pgid),
                );
            }
            let worker = guard
                .as_mut()
                .ok_or_else(|| (503, "worker unavailable".to_owned()))?;
            let deadline = Instant::now() + WORKER_SOLVE_TIMEOUT;
            match f(worker, deadline) {
                Ok(ok) => Ok(ok),
                Err((status, err)) if status >= 500 => {
                    slot.kill_pgid_lockless();
                    if let Some(mut dead) = guard.take() {
                        dead.kill_and_wait();
                    }
                    Err((status, err))
                }
                Err(other) => Err(other),
            }
        }

        fn solve_script(
            &self,
            script: &[u8],
            allow_disk_write: bool,
            priority: WorkerPriority,
        ) -> Result<String, (u16, String)> {
            let input = parse_jsc_request(script, &self.expected_lib, &self.expected_core)?;
            let want_preprocessed = input.output_preprocessed.unwrap_or(false);
            match input.kind.as_str() {
                "player" => {
                    let player = input.player.as_deref().unwrap_or("");
                    let key = self.player_key(player);
                    let cached_pp = self.ensure_preprocessed(
                        &key,
                        player,
                        &input.requests,
                        allow_disk_write,
                        priority,
                    )?;
                    match cached_pp {
                        PreprocessedReady::SolvedNow(mut val) => {
                            if want_preprocessed {
                                attach_preprocessed(&mut val, None);
                            } else {
                                strip_preprocessed(&mut val);
                            }
                            format_result_line(&val)
                        }
                        PreprocessedReady::Cached(pp) => {
                            let mut val =
                                self.solve_using_cached_key(&key, &pp, &input.requests, priority)?;
                            if want_preprocessed {
                                attach_preprocessed(&mut val, Some(pp));
                            } else {
                                strip_preprocessed(&mut val);
                            }
                            format_result_line(&val)
                        }
                    }
                }
                "preprocessed" => {
                    let pp = input.preprocessed_player.as_deref().unwrap_or("");
                    let key = self.preprocessed_key(pp);
                    let mut val =
                        self.solve_using_cached_key(&key, pp, &input.requests, priority)?;
                    strip_preprocessed(&mut val);
                    format_result_line(&val)
                }
                _ => Err((422, "unsupported jsc input".to_owned())),
            }
        }

        fn ensure_preprocessed(
            &self,
            key: &str,
            player: &str,
            requests: &[EjsChallengeRequest],
            allow_disk_write: bool,
            priority: WorkerPriority,
        ) -> Result<PreprocessedReady, (u16, String)> {
            let deadline = Instant::now() + IN_FLIGHT_WAIT_CAP;
            let mut compiles = self
                .in_flight_compiles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut joined_other = false;
            while compiles.contains(key) {
                if self.stopped.load(Ordering::Acquire) {
                    return Err((503, "broker stopped".to_owned()));
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next_guard, _) = self
                    .in_flight_condvar
                    .wait_timeout(compiles, rem)
                    .unwrap_or_else(PoisonError::into_inner);
                compiles = next_guard;
                joined_other = true;
            }
            if let Some(pp) = self.get_ram(key) {
                return Ok(PreprocessedReady::Cached(pp));
            }
            if let Some(pp) = self.read_disk(key) {
                self.put_ram(key, &pp);
                return Ok(PreprocessedReady::Cached(pp));
            }
            if joined_other && compiles.contains(key) && priority == WorkerPriority::Background {
                return Err((503, "compile in progress".to_owned()));
            }
            let inserted = compiles.insert(key.to_owned());
            drop(compiles);

            let compile_res =
                self.compile_player_in_worker(key, player, requests, allow_disk_write, priority);
            if inserted {
                let mut compiles = self
                    .in_flight_compiles
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                compiles.remove(key);
                self.in_flight_condvar.notify_all();
            }
            compile_res
        }

        fn compile_player_in_worker(
            &self,
            key: &str,
            player: &str,
            requests: &[EjsChallengeRequest],
            allow_disk_write: bool,
            priority: WorkerPriority,
        ) -> Result<PreprocessedReady, (u16, String)> {
            let reply = self.with_worker(priority, |worker, deadline| {
                let res = worker
                    .send_cmd(
                        WorkerReq {
                            op: "preprocess",
                            key: Some(key),
                            player: Some(player),
                            preprocessed_player: None,
                            requests: Some(requests),
                        },
                        &self.stopped,
                        deadline.saturating_duration_since(Instant::now()),
                    )
                    .map_err(|e| (502, format!("worker io failed: {e}")))?;
                if !res.ok {
                    return Err((
                        422,
                        res.error.unwrap_or_else(|| "preprocess failed".to_owned()),
                    ));
                }
                worker.record_loaded_key(key);
                res.result
                    .ok_or_else(|| (502, "missing result from worker".to_owned()))
            })?;

            if let Some(pp) = reply
                .get("preprocessed_player")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.put_ram(key, pp);
                if allow_disk_write {
                    self.write_disk(key, pp);
                }
            }
            Ok(PreprocessedReady::SolvedNow(reply))
        }

        fn solve_using_cached_key(
            &self,
            key: &str,
            preprocessed: &str,
            requests: &[EjsChallengeRequest],
            priority: WorkerPriority,
        ) -> Result<Value, (u16, String)> {
            self.with_worker(priority, |worker, deadline| {
                let rem = || deadline.saturating_duration_since(Instant::now());
                if !worker.has_loaded_key(key) {
                    let loaded = worker
                        .send_cmd(
                            WorkerReq {
                                op: "load_preprocessed",
                                key: Some(key),
                                player: None,
                                preprocessed_player: Some(preprocessed),
                                requests: None,
                            },
                            &self.stopped,
                            rem(),
                        )
                        .map_err(|e| (502, format!("worker load failed: {e}")))?;
                    if !loaded.ok {
                        return Err((
                            502,
                            loaded.error.unwrap_or_else(|| "load failed".to_owned()),
                        ));
                    }
                    worker.record_loaded_key(key);
                }
                let mut res = worker
                    .send_cmd(
                        WorkerReq {
                            op: "solve_cached",
                            key: Some(key),
                            player: None,
                            preprocessed_player: None,
                            requests: Some(requests),
                        },
                        &self.stopped,
                        rem(),
                    )
                    .map_err(|e| (502, format!("worker solve failed: {e}")))?;
                if !res.ok && res.error.as_deref() == Some("cache_miss") {
                    let reloaded = worker
                        .send_cmd(
                            WorkerReq {
                                op: "load_preprocessed",
                                key: Some(key),
                                player: None,
                                preprocessed_player: Some(preprocessed),
                                requests: None,
                            },
                            &self.stopped,
                            rem(),
                        )
                        .map_err(|e| (502, format!("worker reload failed: {e}")))?;
                    if !reloaded.ok {
                        return Err((
                            502,
                            reloaded.error.unwrap_or_else(|| "reload failed".to_owned()),
                        ));
                    }
                    worker.record_loaded_key(key);
                    res = worker
                        .send_cmd(
                            WorkerReq {
                                op: "solve_cached",
                                key: Some(key),
                                player: None,
                                preprocessed_player: None,
                                requests: Some(requests),
                            },
                            &self.stopped,
                            rem(),
                        )
                        .map_err(|e| (502, format!("worker retry failed: {e}")))?;
                }
                if !res.ok {
                    return Err((
                        422,
                        res.error
                            .unwrap_or_else(|| "solve_cached failed".to_owned()),
                    ));
                }
                res.result
                    .ok_or_else(|| (502, "missing result from worker".to_owned()))
            })
        }
    }

    enum PreprocessedReady {
        SolvedNow(Value),
        Cached(String),
    }

    fn strip_preprocessed(value: &mut Value) {
        if let Value::Object(map) = value {
            map.remove("preprocessed_player");
        }
    }

    fn attach_preprocessed(value: &mut Value, cached_pp: Option<String>) {
        let Value::Object(map) = value else {
            return;
        };
        if let Some(pp) = cached_pp {
            let mut next = Map::with_capacity(map.len() + 1);
            for (k, v) in std::mem::take(map) {
                next.insert(k, v);
            }
            next.insert("preprocessed_player".to_owned(), Value::String(pp));
            *map = next;
        }
    }

    fn format_result_line(value: &Value) -> Result<String, (u16, String)> {
        let mut s =
            serde_json::to_string(value).map_err(|e| (500, format!("json encode failed: {e}")))?;
        s.push('\n');
        Ok(s)
    }

    fn build_direct_requests(
        requests: &[EjsDirectRequest],
    ) -> Result<Vec<EjsChallengeRequest>, String> {
        if requests.len() > 64 {
            return Err("too many challenge requests".to_owned());
        }
        let mut out = Vec::with_capacity(requests.len());
        for req in requests {
            if !matches!(req.kind.as_str(), "n" | "sig") || req.challenges.len() > 256 {
                return Err("unsupported challenge request".to_owned());
            }
            if req.challenges.iter().any(|c| c.len() > 4096) {
                return Err("challenge string too long".to_owned());
            }
            out.push(EjsChallengeRequest {
                kind: req.kind.clone(),
                challenges: req.challenges.clone(),
            });
        }
        Ok(out)
    }

    fn extract_direct_result(
        reqs: &[EjsChallengeRequest],
        val: &Value,
    ) -> Result<EjsDirectResult, String> {
        if val.get("type").and_then(Value::as_str) != Some("result") {
            let msg = val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("solver error");
            return Err(msg.to_owned());
        }
        let Some(responses) = val.get("responses").and_then(Value::as_array) else {
            return Err("missing solver responses array".to_owned());
        };
        if responses.len() != reqs.len() {
            return Err("solver response count mismatch".to_owned());
        }
        let mut out = EjsDirectResult::default();
        for (req, resp) in reqs.iter().zip(responses.iter()) {
            if resp.get("type").and_then(Value::as_str) != Some("result") {
                let msg = resp
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("challenge solve error");
                return Err(msg.to_owned());
            }
            let Some(data) = resp.get("data").and_then(Value::as_object) else {
                return Err("missing challenge response data".to_owned());
            };
            let target = if req.kind == "n" {
                &mut out.n
            } else {
                &mut out.sig
            };
            for (k, v) in data {
                if let Some(s) = v.as_str() {
                    target.insert(k.clone(), s.to_owned());
                }
            }
        }
        Ok(out)
    }

    fn clear_disk_cache_dir(dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_file() {
                continue;
            }
            let name = entry.file_name();
            let lossy = name.to_string_lossy();
            if lossy.ends_with(".js") || lossy.ends_with(".json") || lossy.starts_with(".ejs-tmp-")
            {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(dir);
    }

    fn prune_shim_tmp_dir(dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && let Ok(mtime) = meta.modified()
                && now.duration_since(mtime).unwrap_or_default() >= STALE_TMP_AGE
            {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn prune_disk_cache(dir: &Path, keep: Option<&Path>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut files: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with(".ejs-tmp-") {
                if let Ok(meta) = entry.metadata()
                    && let Ok(mtime) = meta.modified()
                    && now.duration_since(mtime).unwrap_or_default() >= Duration::from_secs(30)
                {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("js") {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((path, mtime, meta.len()));
            }
        }
        files.sort_by_key(|(path, mtime, _)| {
            let is_keep = keep.is_some_and(|k| k == path);
            (is_keep, *mtime)
        });
        let mut total_bytes: u64 = files.iter().map(|(_, _, len)| *len).sum();
        let mut count = files.len();
        for (path, _, len) in files {
            if count <= MAX_DISK_CACHE_FILES && total_bytes <= MAX_DISK_CACHE_TOTAL_BYTES {
                break;
            }
            if keep.is_some_and(|k| k == path) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                count = count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn write_executable(path: &Path, content: &str) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, content).unwrap();
            fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
        }

        const TEST_LIB_JS: &str = "const lib = { helper: (x) => 'p:' + x };\n";
        const TEST_CORE_JS: &str = r#"const jsc = {
  default(input) {
    if (input.type === 'player') {
      const pp = 'PRE:' + input.player;
      return {
        type: 'result',
        responses: (input.requests || []).map((r) => ({
          type: 'result',
          data: Object.fromEntries(r.challenges.map((c) => [c, 'SOLVED:' + input.player + ':' + c]))
        })),
        ...(input.output_preprocessed ? { preprocessed_player: pp } : {})
      };
    }
    return {
      type: 'result',
      responses: (input.requests || []).map((r) => ({
        type: 'result',
        data: Object.fromEntries(r.challenges.map((c) => [c, 'CACHED:' + input.preprocessed_player + ':' + c]))
      }))
    };
  }
};
"#;

        fn build_test_script(lib: &str, core: &str, json_payload: &str) -> String {
            format!("{lib}\n{core}\nconsole.log(JSON.stringify(jsc.default({json_payload})));\n")
        }

        fn create_fake_deno_fixture(dir: &Path, log_file: &Path) -> (PathBuf, PathBuf) {
            let yt_dlp = dir.join("yt-dlp/current/yt-dlp");
            let solver_dir = dir.join("yt-dlp/current/_internal/yt_dlp_ejs/yt/solver");
            write_executable(&yt_dlp, "#!/bin/sh\nexit 0\n");
            fs::create_dir_all(&solver_dir).unwrap();
            fs::write(solver_dir.join("lib.min.js"), TEST_LIB_JS).unwrap();
            fs::write(solver_dir.join("core.min.js"), TEST_CORE_JS).unwrap();

            let fake_worker_py = dir.join("fake-worker.py");
            let worker_body = r#"import json, re, sys, time
worker_js = open(sys.argv[1], encoding="utf-8").read()
wlog = sys.argv[2]
m = re.search(r'const NONCE = "([^"]+)"', worker_js)
nonce = m.group(1)
def send(req_id, obj):
    print(f"OKP_EJS_FRAME:{nonce}:{req_id}:" + json.dumps(obj), flush=True)
send(0, {"ok": True, "ready": True})
cache = {}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id", 0)
    op = msg.get("op")
    player = msg.get("player", "")
    if player == "HANG_FOREVER":
        time.sleep(60)
        continue
    if player.startswith("SLOW_BG_"):
        time.sleep(0.6)
    if op == "preprocess":
        if player == "STRAY_STDOUT":
            print("STRAY_NOISE_BEFORE_FRAME", flush=True)
            print('{"ok":true,"hijack":true}', flush=True)
        pp = "PRE:" + player
        cache[msg["key"]] = pp
        with open(wlog, "a") as wf:
            wf.write("preprocess:" + msg["key"] + "\n")
        res = {
            "type": "result",
            "responses": [
                {"type": "result", "data": {c: "PRE:" + c for c in req["challenges"]}}
                for req in msg.get("requests", [])
            ],
            "preprocessed_player": pp,
        }
        send(req_id, {"ok": True, "result": res})
    elif op == "load_preprocessed":
        cache[msg["key"]] = msg["preprocessed_player"]
        with open(wlog, "a") as wf:
            wf.write("load:" + msg["key"] + "\n")
        send(req_id, {"ok": True})
    elif op == "solve_cached":
        pp = cache.get(msg["key"])
        with open(wlog, "a") as wf:
            wf.write("cached:" + msg["key"] + "\n")
        if pp is None:
            send(req_id, {"ok": False, "error": "cache_miss"})
        else:
            res = {
                "type": "result",
                "responses": [
                    {"type": "result", "data": {c: "CACHED:" + pp + ":" + c for c in req["challenges"]}}
                    for req in msg.get("requests", [])
                ],
            }
            send(req_id, {"ok": True, "result": res})
"#;
            fs::write(&fake_worker_py, worker_body).unwrap();

            let fake_deno = dir.join("fake-deno");
            let python_script = format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "deno 2.0.0-test"
  exit 0
fi
echo "ARGS=$*" >> '{log}'
if [ "$1" = "run" ]; then
  for a in "$@"; do last="$a"; done
  if [ -f "$last" ] && grep -q "_okpWorkerMain" "$last"; then
    exec python3 '{worker_py}' "$last" '{log}.worker'
  fi
fi
IN_LEN=$(wc -c | tr -d '[:space:]')
printf 'FALLBACK_LEN=%s\n' "$IN_LEN" >> '{log}'
printf '{{"fallback":true,"stdin_len":%s}}\n' "$IN_LEN"
"#,
                log = log_file.display(),
                worker_py = fake_worker_py.display()
            );
            write_executable(&fake_deno, &python_script);
            (yt_dlp, fake_deno)
        }

        #[test]
        fn uds_auth_before_body_and_caches_without_token_in_env() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-uds");
            let cache_dir = root.path().join("yt-ejs");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);

            let broker = EjsBroker::start(&yt_dlp, &fake_deno, Some(&cache_dir))
                .expect("broker starts for bundled solver");
            assert!(broker.wait_worker_ready_for_test());

            // F6: token must NEVER appear in env_vars.
            let env = broker.env_vars(true, true);
            assert!(
                env.iter().all(|(k, v)| k != "OKP_EJS_TOKEN"
                    && !v.to_string_lossy().contains(&broker.inner.token))
            );

            let script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"PLAYER_V1","requests":[{"type":"n","challenges":["abc"]}],"output_preprocessed":true}"#,
            );

            // F6: Wrong token gets HTTP 403 immediately over UDS WITHOUT reading huge claimed body!
            let mut unix = UnixStream::connect(broker.sock_path()).unwrap();
            let partial = format!(
                "POST /solve HTTP/1.1\r\nHost: localhost\r\nX-OKP-Token: wrong\r\nContent-Length: 999999\r\n\r\n{}",
                &script[..20]
            );
            unix.write_all(partial.as_bytes()).unwrap();
            let mut resp = String::new();
            unix.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "{resp}");

            // 2. X-OKP-Cache-Write=0 computes without writing persistent disk cache.
            let out_no_write = broker
                .solve_script_for_test(&script, false, WorkerPriority::Foreground)
                .unwrap();
            assert!(
                out_no_write.contains("\"abc\":\"PRE:abc\""),
                "{out_no_write}"
            );
            assert!(
                out_no_write.contains("\"preprocessed_player\":\"PRE:PLAYER_V1\""),
                "{out_no_write}"
            );
            assert!(!cache_dir.exists() || fs::read_dir(&cache_dir).unwrap().next().is_none());

            // 3. RAM cache hit avoids re-preprocessing.
            let out_ram = broker
                .solve_script_for_test(&script, false, WorkerPriority::Foreground)
                .unwrap();
            assert!(
                out_ram.contains("\"abc\":\"CACHED:PRE:PLAYER_V1:abc\""),
                "{out_ram}"
            );

            // 4. Write disk cache cleanly, leave stale .ejs-tmp-* behind, and prove next broker prunes it & hits disk.
            let script2 = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"PLAYER_V2","requests":[{"type":"sig","challenges":["s1"]}],"output_preprocessed":true}"#,
            );
            let _ = broker
                .solve_script_for_test(&script2, true, WorkerPriority::Foreground)
                .unwrap();
            assert_eq!(fs::read_dir(&cache_dir).unwrap().count(), 1);
            drop(broker);

            let broker2 = EjsBroker::start(&yt_dlp, &fake_deno, Some(&cache_dir)).unwrap();
            assert!(broker2.wait_worker_ready_for_test());
            let out_disk = broker2
                .solve_script_for_test(&script2, false, WorkerPriority::Foreground)
                .unwrap();
            assert!(
                out_disk.contains("\"s1\":\"CACHED:PRE:PLAYER_V2:s1\""),
                "{out_disk}"
            );
            let worker_ops = fs::read_to_string(format!("{}.worker", log_file.display())).unwrap();
            let preprocess_v2 = worker_ops
                .lines()
                .filter(|line| line.starts_with("preprocess:"))
                .count();
            assert_eq!(preprocess_v2, 2, "worker ops:\n{worker_ops}");
        }

        #[test]
        fn solver_mismatch_returns_409_and_shim_falls_back_cleanly() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-409");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);

            let broker = EjsBroker::start(&yt_dlp, &fake_deno, Some(root.path())).unwrap();
            assert!(broker.wait_worker_ready_for_test());

            // F4: script with updated/mutated solver code must return 409 Conflict.
            let updated_script = build_test_script(
                "const lib = { helper: (x) => 'v2:' + x };\n",
                TEST_CORE_JS,
                r#"{"type":"player","player":"PLAYER_NEW","requests":[{"type":"n","challenges":["n1"]}]}"#,
            );
            let err = broker
                .solve_script_for_test(&updated_script, false, WorkerPriority::Foreground)
                .unwrap_err();
            assert_eq!(err.0, 409, "{err:?}");

            // Through the shim over UDS + curl --config: 409 replays seamlessly to real deno,
            // and temp files live strictly inside OKP_EJS_TMP (not $TMPDIR).
            let ext_tmp = root.path().join("caller-tmp");
            fs::create_dir_all(&ext_tmp).unwrap();
            let mut child = crate::process_spawn::spawn(
                Command::new(broker.shim_path())
                    .args(["run", "--no-prompt", "-"])
                    .envs(broker.env_vars(false, true))
                    .env("TMPDIR", &ext_tmp)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(updated_script.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.contains(&format!("\"stdin_len\":{}", updated_script.len())),
                "{stdout}"
            );
            assert_eq!(
                fs::read_dir(&ext_tmp).unwrap().count(),
                0,
                "shim must never write temp files to caller TMPDIR"
            );
            assert_eq!(
                fs::read_dir(&broker.inner.shim_tmp_dir).unwrap().count(),
                0,
                "shim trap cleans normal exits inside OKP_EJS_TMP"
            );
        }

        #[test]
        fn hung_worker_drop_never_deadlocks_and_kills_child_fast() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-hung-drop");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);

            let broker = EjsBroker::start(&yt_dlp, &fake_deno, None).unwrap();
            assert!(broker.wait_worker_ready_for_test());

            let child_pid = {
                let guard = broker.inner.fg_slot.worker.lock().unwrap();
                guard.as_ref().unwrap().child.id() as libc::pid_t
            };
            let broker_inner = Arc::clone(&broker.inner);
            let hang_script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"HANG_FOREVER","requests":[{"type":"n","challenges":["h1"]}]}"#,
            );
            let solve_thread = thread::spawn(move || {
                broker_inner.solve_script(hang_script.as_bytes(), false, WorkerPriority::Foreground)
            });

            // Wait briefly for worker solve to hold fg_slot mutex.
            thread::sleep(Duration::from_millis(120));
            let drop_started = Instant::now();
            drop(broker);
            let solve_res = solve_thread.join().unwrap();
            assert!(solve_res.is_err());
            assert!(
                drop_started.elapsed() < Duration::from_secs(2),
                "Drop blocked on in-flight solve for {:?}",
                drop_started.elapsed()
            );
            let gone = (0..40).any(|_| {
                if unsafe { libc::kill(child_pid, 0) } != 0 {
                    true
                } else {
                    thread::sleep(Duration::from_millis(10));
                    false
                }
            });
            assert!(gone, "hung worker pid {child_pid} survived Drop");
        }

        #[test]
        fn nonce_framing_ignores_stray_stdout_and_fg_bypasses_slow_bg_slot() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-fgbg");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);

            let broker = Arc::new(EjsBroker::start(&yt_dlp, &fake_deno, None).unwrap());
            assert!(broker.wait_worker_ready_for_test());

            // 1. F5: stray stdout + spoofed JSON line cannot desynchronize nonce-framed reply.
            let stray_script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"STRAY_STDOUT","requests":[{"type":"n","challenges":["c1"]}]}"#,
            );
            let out_stray = broker
                .solve_script_for_test(&stray_script, false, WorkerPriority::Foreground)
                .unwrap();
            assert!(out_stray.contains("\"c1\":\"PRE:c1\""), "{out_stray}");

            // 2. F9: slow Background solve never delays Foreground solve.
            let bg_script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"SLOW_BG_1","requests":[{"type":"n","challenges":["b1"]}]}"#,
            );
            let fg_script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"FAST_FG_1","requests":[{"type":"n","challenges":["f1"]}]}"#,
            );
            let b_bg = Arc::clone(&broker);
            let bg_handle = thread::spawn(move || {
                b_bg.solve_script_for_test(&bg_script, false, WorkerPriority::Background)
            });
            thread::sleep(Duration::from_millis(80));
            let fg_start = Instant::now();
            let fg_out = broker
                .solve_script_for_test(&fg_script, false, WorkerPriority::Foreground)
                .unwrap();
            let fg_elapsed = fg_start.elapsed();
            assert!(fg_out.contains("\"f1\":\"PRE:f1\""), "{fg_out}");
            assert!(
                fg_elapsed < Duration::from_millis(450),
                "foreground waited on slow background slot: {fg_elapsed:?}"
            );
            assert!(
                bg_handle
                    .join()
                    .unwrap()
                    .unwrap()
                    .contains("\"b1\":\"PRE:b1\"")
            );
        }

        #[test]
        fn worker_send_cmd_enforces_deadline_timeout() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-timeout");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);

            let stopped = AtomicBool::new(false);
            let pgid = Arc::new(AtomicI32::new(0));
            let worker_js = root.path().join("worker.js");
            let nonce = "testnonce0123456789";
            fs::write(
                &worker_js,
                build_worker_script(TEST_LIB_JS, TEST_CORE_JS, nonce),
            )
            .unwrap();
            let _ = yt_dlp;
            let deno_dir = root.path().join("d");
            fs::create_dir_all(&deno_dir).unwrap();
            let mut w = EjsWorker::spawn(
                &fake_deno,
                &worker_js,
                &deno_dir,
                nonce,
                &stopped,
                Arc::clone(&pgid),
            )
            .unwrap();
            let started = Instant::now();
            let err = w
                .send_cmd(
                    WorkerReq {
                        op: "preprocess",
                        key: Some("k"),
                        player: Some("HANG_FOREVER"),
                        preprocessed_player: None,
                        requests: None,
                    },
                    &stopped,
                    Duration::from_millis(200),
                )
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(2));
            w.kill_and_wait();
        }

        #[test]
        fn stale_tmp_pruned_and_excess_connections_return_503() {
            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-prune-503");
            let log_file = root.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(root.path(), &log_file);
            let cache_dir = root.path().join("disk-cache");
            fs::create_dir_all(&cache_dir).unwrap();

            let stale_tmp = cache_dir.join(".ejs-tmp-stale.js");
            let fresh_tmp = cache_dir.join(".ejs-tmp-fresh.js");
            fs::write(&stale_tmp, b"stale").unwrap();
            let stale_file = fs::OpenOptions::new().write(true).open(&stale_tmp).unwrap();
            stale_file
                .set_modified(SystemTime::now() - Duration::from_secs(120))
                .unwrap();
            fs::write(&fresh_tmp, b"fresh").unwrap();

            let broker = EjsBroker::start(&yt_dlp, &fake_deno, Some(&cache_dir)).unwrap();
            assert!(broker.wait_worker_ready_for_test());

            // 1. Triggers prune_disk_cache: stale >=30s removed, fresh kept.
            let script = build_test_script(
                TEST_LIB_JS,
                TEST_CORE_JS,
                r#"{"type":"player","player":"PLAYER_PRUNE","requests":[{"type":"n","challenges":["p1"]}],"output_preprocessed":true}"#,
            );
            let out = broker
                .solve_script_for_test(&script, true, WorkerPriority::Foreground)
                .unwrap();
            assert!(out.contains("\"p1\":\"PRE:p1\""), "{out}");
            assert!(!stale_tmp.exists(), "stale .ejs-tmp-* was not pruned");
            assert!(fresh_tmp.exists(), "fresh .ejs-tmp-* should be kept");

            // 2. F6: wrong token fails 403 before reading body.
            {
                let mut bad = UnixStream::connect(broker.sock_path()).unwrap();
                bad.write_all(
                    b"POST /solve HTTP/1.1\r\nHost: localhost\r\nX-OKP-Token: wrong\r\nContent-Length: 99999\r\n\r\n",
                )
                .unwrap();
                bad.flush().unwrap();
                let mut resp = String::new();
                bad.read_to_string(&mut resp).unwrap();
                assert!(resp.starts_with("HTTP/1.1 403 "), "{resp}");
            }

            // Verify `--version` fast path reads OKP_EJS_VER_FILE while keeping env immutable.
            let ver_out = crate::process_spawn::spawn(
                Command::new(broker.shim_path())
                    .arg("--version")
                    .envs(broker.env_vars(false, true))
                    .stdout(Stdio::piped()),
            )
            .unwrap()
            .wait_with_output()
            .unwrap();
            assert!(ver_out.status.success());
            assert_eq!(
                String::from_utf8_lossy(&ver_out.stdout).trim(),
                "deno 2.0.0-test"
            );

            // 3. Occupy all MAX_ACTIVE_CONNS slots past header validation (Expect: 100-continue),
            // then assert the (MAX_ACTIVE_CONNS + 1)th connection gets 503 immediately.
            let hdr = format!(
                "POST /solve HTTP/1.1\r\nHost: localhost\r\nX-OKP-Token: {}\r\nContent-Length: 16\r\nExpect: 100-continue\r\n\r\n",
                broker.token_for_test()
            );
            let mut held = Vec::new();
            for _ in 0..MAX_ACTIVE_CONNS {
                let mut s = UnixStream::connect(broker.sock_path()).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                s.write_all(hdr.as_bytes()).unwrap();
                s.flush().unwrap();
                let mut buf = [0u8; 64];
                let n = s.read(&mut buf).unwrap();
                let ack = String::from_utf8_lossy(&buf[..n]);
                assert!(ack.contains("100 Continue"), "{ack}");
                held.push(s);
            }

            let mut overflow = UnixStream::connect(broker.sock_path()).unwrap();
            // The broker answers 503 and closes right away; on macOS setsockopt on a socket
            // whose peer already closed fails with EINVAL, so the timeout is best effort
            // (the 503 is already buffered and the read returns at EOF).
            let _ = overflow.set_read_timeout(Some(Duration::from_secs(2)));
            let mut resp = String::new();
            overflow.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 503 "), "{resp}");
            drop(held);
        }

        #[test]
        fn real_bundled_solver_and_deno_roundtrip_if_configured() {
            let (Some(yt_dlp), Some(deno)) = (
                std::env::var_os("OKP_TEST_REAL_YT_DLP"),
                std::env::var_os("OKP_TEST_REAL_DENO"),
            ) else {
                return;
            };
            let yt_dlp = PathBuf::from(yt_dlp);
            let deno = PathBuf::from(deno);
            let (lib_path, core_path) =
                find_bundled_solver(&yt_dlp).expect("bundled solver next to OKP_TEST_REAL_YT_DLP");
            let lib_js = fs::read_to_string(lib_path).unwrap();
            let core_js = fs::read_to_string(core_path).unwrap();

            let root = okp_test_fixtures::unique_temp_dir("okp-ejs-real-roundtrip");
            let cache_dir = root.path().join("yt-ejs");
            let broker = EjsBroker::start(&yt_dlp, &deno, Some(&cache_dir))
                .expect("real EjsBroker must start");
            assert!(
                broker.wait_worker_ready_for_test(),
                "real Deno worker failed to become ready"
            );

            // Real yt-dlp EJS glue around lib.min.js + core.min.js.
            let glue = "\nfunction require(name) { const result = (lib?.lib ?? lib)[name]; if (!result) throw `Missing: ${name}`; return result; }\n";
            let player = "var _yt_player={};(function(g){var window=this;g.n=function(a){return a+(typeof Deno==='undefined'?'_NODENO':'_HASDENO');};})(_yt_player);";
            let payload = serde_json::json!({
                "type": "player",
                "player": player,
                "requests": [],
                "output_preprocessed": true,
            });
            let script = format!(
                "{lib_js}\n{glue}\n{core_js}\nconsole.log(JSON.stringify(jsc.default({payload})));\n"
            );

            // 1. Cold solve over real shim (curl -> UDS -> real Deno 2.9.9 Web Worker) -> HTTP 200.
            let run_shim = |input: &str, allow_write: bool| -> String {
                let mut child = crate::process_spawn::spawn(
                    Command::new(broker.shim_path())
                        .args(["run", "--no-prompt", "--no-remote", "--no-config", "-"])
                        .envs(broker.env_vars(allow_write, true))
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped()),
                )
                .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "shim failed: rc={:?} stderr={}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8_lossy(&out.stdout).into_owned()
            };

            let t_cold = Instant::now();
            let out_cold = run_shim(&script, true);
            let cold_elapsed = t_cold.elapsed();
            let cold_json: Value = serde_json::from_str(out_cold.trim()).unwrap();
            assert_eq!(cold_json["type"], "result", "{cold_json}");
            assert!(
                cold_json["preprocessed_player"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
                "{cold_json}"
            );
            assert_eq!(
                fs::read_dir(&cache_dir).unwrap().count(),
                1,
                "disk cache entry should be persisted"
            );

            // Verify inside real core.min.js + inner Web Worker that `globalThis.Deno` is absent (`undefined`).
            let pre_script = format!(
                "{lib_js}\n{glue}\n{core_js}\nconsole.log(JSON.stringify(jsc.default({})));\n",
                serde_json::json!({
                    "type": "preprocessed",
                    "preprocessed_player": "_result.n = (a) => a + ':' + (typeof Deno);",
                    "requests": [{"type": "n", "challenges": ["probe"]}],
                })
            );
            let pre_out = broker
                .solve_script_for_test(&pre_script, false, WorkerPriority::Foreground)
                .unwrap();
            let pre_json: Value = serde_json::from_str(&pre_out).unwrap();
            assert_eq!(pre_json["type"], "result", "{pre_json}");
            assert_eq!(
                pre_json["responses"][0]["data"]["probe"], "probe:undefined",
                "globalThis.Deno must be undefined inside inner Web Worker: {pre_json}"
            );

            // 2. Warm cached solve (new broker with same cache_dir -> disk cache hit, skip cold AST work).
            drop(broker);
            let broker2 = EjsBroker::start(&yt_dlp, &deno, Some(&cache_dir)).unwrap();
            assert!(broker2.wait_worker_ready_for_test());
            let t_warm = Instant::now();
            let out_warm = broker2
                .solve_script_for_test(&script, false, WorkerPriority::Foreground)
                .unwrap();
            let warm_elapsed = t_warm.elapsed();
            let warm_json: Value = serde_json::from_str(&out_warm).unwrap();
            assert_eq!(warm_json["type"], "result", "{warm_json}");
            eprintln!(
                "REAL_EJS_ROUNDTRIP cold_ms={:.2} warm_ms={:.2}",
                cold_elapsed.as_secs_f64() * 1000.0,
                warm_elapsed.as_secs_f64() * 1000.0
            );

            // 3. Mutated solver returns 409 Conflict from broker2, and shim falls back cleanly to real Deno.
            let mutated_lib = lib_js.replacen("var lib", "var __okp_mut=1;var lib", 1);
            assert_ne!(mutated_lib, lib_js);
            let mutated_script = format!(
                "{mutated_lib}\n{glue}\n{core_js}\nconsole.log(JSON.stringify(jsc.default({payload})));\n"
            );
            let err_409 = broker2
                .solve_script_for_test(&mutated_script, false, WorkerPriority::Foreground)
                .unwrap_err();
            assert_eq!(err_409.0, 409, "{err_409:?}");
            let mut fb_child = crate::process_spawn::spawn(
                Command::new(broker2.shim_path())
                    .args(["run", "--no-prompt", "--no-remote", "--no-config", "-"])
                    .envs(broker2.env_vars(false, true))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .unwrap();
            fb_child
                .stdin
                .take()
                .unwrap()
                .write_all(mutated_script.as_bytes())
                .unwrap();
            let fb_out = fb_child.wait_with_output().unwrap();
            assert!(fb_out.status.success(), "{fb_out:?}");
            let fb_json: Value =
                serde_json::from_str(String::from_utf8_lossy(&fb_out.stdout).trim()).unwrap();
            assert_eq!(fb_json["type"], "result", "{fb_json}");
        }

        #[test]
        fn solve_direct_by_key_caches_and_wipes_cleanly() {
            let dir = okp_test_fixtures::unique_temp_dir("okp-ejs-direct-cache");
            let log_file = dir.path().join("deno.log");
            let (yt_dlp, fake_deno) = create_fake_deno_fixture(dir.path(), &log_file);
            let cache_dir = dir.path().join("yt-ejs-account");
            let broker = EjsBroker::start(&yt_dlp, &fake_deno, Some(&cache_dir)).unwrap();
            assert!(broker.wait_worker_ready_for_test());
            assert!(!broker.has_cached_player("pid12345"));

            let reqs = vec![
                EjsDirectRequest {
                    kind: "n".to_owned(),
                    challenges: vec!["n1".to_owned()],
                },
                EjsDirectRequest {
                    kind: "sig".to_owned(),
                    challenges: vec!["s1".to_owned()],
                },
            ];
            let cold = broker
                .solve_direct_by_key(
                    "pid12345",
                    Some("RAW_JS"),
                    &reqs,
                    true,
                    WorkerPriority::Foreground,
                )
                .unwrap();
            assert_eq!(cold.n.get("n1").map(String::as_str), Some("PRE:n1"));
            assert_eq!(cold.sig.get("s1").map(String::as_str), Some("PRE:s1"));
            assert!(broker.has_cached_player("pid12345"));

            // New broker reading disk cache must solve without raw player_js.
            drop(broker);
            let broker2 = EjsBroker::start(&yt_dlp, &fake_deno, Some(&cache_dir)).unwrap();
            assert!(broker2.wait_worker_ready_for_test());
            assert!(broker2.has_cached_player("pid12345"));
            let warm = broker2
                .solve_direct_by_key("pid12345", None, &reqs, false, WorkerPriority::Foreground)
                .unwrap();
            assert_eq!(
                warm.n.get("n1").map(String::as_str),
                Some("CACHED:PRE:RAW_JS:n1")
            );
            assert_eq!(
                warm.sig.get("s1").map(String::as_str),
                Some("CACHED:PRE:RAW_JS:s1")
            );
            drop(broker2);

            EjsBroker::clear_disk_cache(&cache_dir);
            assert!(!cache_dir.exists());
        }
    }
}

#[cfg(unix)]
pub use imp::{EjsBroker, EjsDirectRequest, EjsDirectResult, WorkerPriority};

#[cfg(not(unix))]
mod non_unix {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::Arc;

    /// Execution priority lane for concurrent solves.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum WorkerPriority {
        Foreground,
        Background,
    }

    /// Direct in-process JS challenge request (`n` or `sig`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct EjsDirectRequest {
        pub kind: String,
        pub challenges: Vec<String>,
    }

    /// Solved challenge outputs keyed by challenge string.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct EjsDirectResult {
        pub n: HashMap<String, String>,
        pub sig: HashMap<String, String>,
    }

    /// No-op stub on non-Unix platforms (delegates directly to `deno`).
    pub struct EjsBroker;

    impl EjsBroker {
        #[must_use]
        pub fn bundled_solver_hash(_yt_dlp_exe: &Path) -> Option<String> {
            None
        }

        #[must_use]
        pub fn start(
            _yt_dlp_exe: &Path,
            _deno_exe: &Path,
            _cache_dir: Option<&Path>,
        ) -> Option<Arc<Self>> {
            None
        }

        #[must_use]
        pub fn shim_path(&self) -> &Path {
            Path::new("")
        }

        #[must_use]
        pub fn env_vars(
            &self,
            _allow_disk_write: bool,
            _is_foreground: bool,
        ) -> Vec<(String, OsString)> {
            Vec::new()
        }

        #[must_use]
        pub fn solver_hash(&self) -> &str {
            ""
        }

        #[must_use]
        pub fn is_failed(&self) -> bool {
            false
        }

        #[must_use]
        pub fn real_deno_path(&self) -> &Path {
            Path::new("")
        }

        #[must_use]
        pub fn has_cached_player(&self, _player_key: &str) -> bool {
            false
        }

        pub fn solve_direct_by_key(
            &self,
            _player_key: &str,
            _player_js: Option<&str>,
            _requests: &[EjsDirectRequest],
            _allow_disk_write: bool,
            _priority: WorkerPriority,
        ) -> Result<EjsDirectResult, String> {
            Err("unsupported".to_owned())
        }

        pub fn clear_disk_cache(_dir: &Path) {}
    }
}

#[cfg(not(unix))]
pub use non_unix::{EjsBroker, EjsDirectRequest, EjsDirectResult, WorkerPriority};
