//! `caif colab`: one bounded job on a Colab GPU, driven by Google's `colab`
//! tool. Nothing is booked without a person's explicit go for this very run:
//! the go is checked, then written to the journal, and only then is a GPU
//! requested. See `colab/README.md`.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

pub const EXIT_JOB: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_RELEASED: i32 = 3;
pub const EXIT_REFUSED: i32 = 4;
pub const EXIT_TIME: i32 = 124;

const GPUS: [&str; 5] = ["T4", "L4", "A100", "G4", "H100"];

// Runs on the runtime: unpack the job, hand any earlier output in/out, run
// job.py under `timeout`, pack $CAI_OUT back up, and report the exit code.
const REMOTE_STUB: &str = "\
import os, shutil, subprocess, sys, tarfile
for d in ('/content/work', '/content/out'):
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
with tarfile.open('/content/job.tar.gz') as t:
    t.extractall('/content/work', filter='data')
if os.path.isdir('/content/work/previous'):
    shutil.copytree('/content/work/previous', '/content/out', dirs_exist_ok=True)
p = subprocess.Popen(
    ['timeout', '--kill-after=15', '{seconds}', sys.executable, '-u', 'job.py'],
    cwd='/content/work', env=dict(os.environ, CAI_OUT='/content/out'),
    stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace')
for line in p.stdout:
    print(line, end='', flush=True)
rc = p.wait()
with tarfile.open('/content/out.tar.gz', 'w:gz') as t:
    t.add('/content/out', arcname='out')
print('\\nCAI-EXIT', rc, flush=True)
";

/// Arguments of `caif colab run`.
pub struct RunArgs {
    pub go: String,
    pub gpu: String,
    pub max_minutes: f64,
    pub max_units: Option<f64>,
    pub out: Option<PathBuf>,
    pub with: Vec<String>,
    pub job: PathBuf,
}

#[derive(Debug)]
struct Abort {
    message: String,
    code: i32,
}

impl Abort {
    fn new(message: impl Into<String>, code: i32) -> Self {
        Abort {
            message: message.into(),
            code,
        }
    }
}

type Res<T> = Result<T, Abort>;

/// Output is a help, the release of the GPU is a duty: when nobody reads any more
/// (`| head`), `println!` would panic and leave the runtime running.
fn show(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn say(text: &str) {
    show(&format!("[round] {text}\n"));
}

/// Remembers the first interrupting signal (a later one replaces it, as in
/// the Python version). Release code simply does not look at it.
struct SignalWatch {
    flag: Arc<AtomicUsize>,
    ids: Vec<signal_hook::SigId>,
}

impl SignalWatch {
    fn install() -> SignalWatch {
        let flag = Arc::new(AtomicUsize::new(0));
        let mut ids = Vec::new();
        for sig in [
            signal_hook::consts::SIGINT,
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGHUP,
        ] {
            if let Ok(id) = signal_hook::flag::register_usize(sig, Arc::clone(&flag), sig as usize) {
                ids.push(id);
            }
        }
        SignalWatch { flag, ids }
    }

    fn signalled(&self) -> Option<i32> {
        match self.flag.load(Ordering::SeqCst) {
            0 => None,
            n => Some(n as i32),
        }
    }
}

impl Drop for SignalWatch {
    fn drop(&mut self) {
        for id in &self.ids {
            signal_hook::low_level::unregister(*id);
        }
    }
}

fn colab_bin() -> PathBuf {
    match std::env::var_os("CAIF_COLAB") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from("colab"),
    }
}

fn colab_command(cmd: &mut Command) {
    // The session-list format this program parses is the tool's default;
    // do not let an inherited setting switch the tool's API mode under us.
    cmd.env_remove("COLAB_CLI_PUBLIC_API");
    cmd.env("PYTHONUNBUFFERED", "1");
}

fn journal_path() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("CAIF_COLAB_JOURNAL")
        && !v.is_empty()
    {
        return Some(PathBuf::from(v));
    }
    if let Some(v) = std::env::var_os("XDG_STATE_HOME")
        && !v.is_empty()
    {
        let p = PathBuf::from(&v);
        if p.is_absolute() {
            return Some(p.join("caif/colab/bookings.log"));
        }
    }
    if let Some(v) = std::env::var_os("HOME")
        && !v.is_empty()
    {
        return Some(PathBuf::from(v).join(".local/state/caif/colab/bookings.log"));
    }
    // Not the current folder: there each folder would have a journal of its own.
    None
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        crate::civil_from_days(days),
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    format!(
        "{}-{:02}{:02}{:02}",
        crate::civil_from_days(days).replace('-', ""),
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Spend a go (already trimmed): false when the journal at `path` already has it, else `line` is
/// written to the disk. Looking and writing happen under one lock, so that two runs started at the
/// same moment cannot both use it. A journal that cannot be read, understood or written is an error.
fn journal_spend(path: &Path, go: &str, line: &str) -> Result<bool, String> {
    let fail = |what: &str, e: io::Error| format!("cannot {what} journal {}: {e}", path.display());
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| fail("create the folder of", e))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
        .map_err(|e| fail("open", e))?;
    file.lock().map_err(|e| fail("lock", e))?;
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|e| fail("read", e))?;
    for old in text.lines().filter(|l| !l.trim().is_empty()) {
        let value: serde_json::Value = serde_json::from_str(old)
            .map_err(|e| format!("journal {} is corrupt ({e}); refusing to run", path.display()))?;
        match value.get("go").and_then(|v| v.as_str()) {
            Some(used) if used == go => return Ok(false),
            Some(_) => {}
            None => return Err(format!("journal {} has a line without a go", path.display())),
        }
    }
    // A last line cut by a crash is corrupt and refused above, so this starts a new line.
    let start = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    file.write_all(format!("{start}{line}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| fail("write", e))?;
    Ok(true)
}

fn session_name() -> String {
    let mut bytes = [0u8; 4];
    let hex = match File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)) {
        Ok(()) => bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        Err(_) => {
            let mix =
                now_secs().wrapping_mul(1_000_003) ^ ((std::process::id() as u64) << 32) ^ (now_secs().rotate_left(17));
            format!("{mix:08x}")[..8].to_string()
        }
    };
    format!("cai-{hex}")
}

/// Parse `Current balance: <number>` out of `colab usage` output.
fn parse_balance(text: &str) -> Option<f64> {
    let rest = text.split("Current balance:").nth(1)?;
    parse_number_at(rest)
}

/// Parse `Usage rate: <number>/hr`.
fn parse_rate(text: &str) -> Option<f64> {
    let rest = text.split("Usage rate:").nth(1)?;
    parse_number_at(rest)
}

fn parse_number_at(rest: &str) -> Option<f64> {
    let rest = rest.trim_start();
    let taken: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    if taken.is_empty() {
        return None;
    }
    taken.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parse `[name] endpoint | Hardware: KIND | ...` lines.
/// Returns {endpoint: (name, hardware)}.
fn parse_sessions(text: &str) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix('[') else {
            continue;
        };
        let Some(close) = rest.find(']') else {
            continue;
        };
        let name = &rest[..close];
        let after = rest[close + 1..].trim_start();
        let Some(endpoint) = after.split_whitespace().next() else {
            continue;
        };
        let Some(hw_at) = line.find("| Hardware:") else {
            continue;
        };
        let hw_rest = line[hw_at + "| Hardware:".len()..].trim_start();
        let hardware: String = hw_rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() || hardware.is_empty() {
            continue;
        }
        out.insert(endpoint.to_string(), (name.to_string(), hardware));
    }
    out
}

fn exit_lines_marks(text: &str) -> Vec<i64> {
    let mut marks = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("CAI-EXIT ")
            && let Ok(n) = rest.trim().parse::<i64>()
        {
            marks.push(n);
        }
    }
    marks
}

/// What the job hands over while it runs, so a cut session keeps it.
struct Keeper {
    out: PathBuf,
    /// True for append (CAI-KEEP), false for replace (CAI-WRITE).
    files: BTreeMap<String, bool>,
}

impl Keeper {
    fn new(out: PathBuf) -> Keeper {
        Keeper {
            out,
            files: BTreeMap::new(),
        }
    }

    /// Returns Ok(true) when the line was a CAI-KEEP/CAI-WRITE handover.
    fn take(&mut self, line: &str) -> Res<bool> {
        let (keep, rest) = if let Some(r) = line.strip_prefix("CAI-KEEP ") {
            (true, r)
        } else if let Some(r) = line.strip_prefix("CAI-WRITE ") {
            (false, r)
        } else {
            return Ok(false);
        };
        let Some((name, text)) = rest.split_once(' ') else {
            return Ok(false);
        };
        if !valid_keeper_name(name) {
            return Ok(false);
        }
        fs::create_dir_all(&self.out)
            .map_err(|e| Abort::new(format!("cannot create {}: {e}", self.out.display()), EXIT_JOB))?;
        let path = self.out.join(name);
        if keep {
            end_line(&path);
            append_line(&path, text)
        } else {
            fs::write(&path, format!("{text}\n"))
                .map_err(|e| Abort::new(format!("cannot write {}: {e}", path.display()), EXIT_JOB))
        }?;
        self.files.insert(name.to_string(), keep);
        Ok(true)
    }
}

fn valid_keeper_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() || c == '_' => {}
        _ => return false,
    }
    // No slash: the name stays one file inside the output folder.
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// A file cut in the middle of a line gets its newline before we append.
fn end_line(path: &Path) {
    use std::io::{Read as _, Seek, SeekFrom};
    let Ok(mut f) = OpenOptions::new().read(true).write(true).open(path) else {
        return;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return;
    };
    if len == 0 {
        return;
    }
    if f.seek(SeekFrom::End(-1)).is_err() {
        return;
    }
    let mut byte = [0u8; 1];
    if f.read_exact(&mut byte).is_ok() && byte[0] != b'\n' {
        let _ = f.write_all(b"\n");
    }
}

fn append_line(path: &Path, text: &str) -> Res<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| Abort::new(format!("cannot open {}: {e}", path.display()), EXIT_JOB))?;
    f.write_all(text.as_bytes())
        .and_then(|()| f.write_all(b"\n"))
        .map_err(|e| Abort::new(format!("cannot write {}: {e}", path.display()), EXIT_JOB))
}

fn status_code(status: &ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        return c;
    }
    #[cfg(unix)]
    if let Some(sig) = status.signal() {
        return -sig;
    }
    -1
}

fn spawn_reader<R: Read + Send + 'static>(reader: R, tx: mpsc::Sender<String>) {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn kill_group(child: &Child) {
    // The child runs in its own process group (see call()); kill the group
    // so helpers it started do not linger.
    let pgid = format!("-{}", child.id());
    let _ = Command::new("kill")
        .args(["-9", &pgid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Run one `colab` command with its own time limit; return (code, output).
/// Output lines taken by the keeper are stored, not shown or collected.
fn call(
    signals: &SignalWatch,
    args: &[String],
    limit: f64,
    interruptible: bool,
    echo: bool,
    mut log: Option<&mut File>,
    mut keeper: Option<&mut Keeper>,
) -> Res<(i32, String)> {
    let mut cmd = Command::new(colab_bin());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    colab_command(&mut cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| Abort::new(format!("cannot run {}: {e}", colab_bin().display()), EXIT_JOB))?;
    let (tx, rx) = mpsc::channel::<String>();
    if let Some(out) = child.stdout.take() {
        spawn_reader(out, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_reader(err, tx);
    }

    let end = Instant::now() + Duration::from_secs_f64(limit.max(0.0));
    let mut collected = String::new();
    let mut status: Option<ExitStatus> = None;
    let mut exited_at: Option<Instant> = None;
    let mut abort: Option<Abort> = None;

    loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(s)) => {
                    status = Some(s);
                    exited_at = Some(Instant::now());
                }
                Ok(None) => {}
                Err(e) => {
                    abort = Some(Abort::new(
                        format!(
                            "cannot wait for `colab {}`: {e}",
                            args.first().map_or("?", String::as_str)
                        ),
                        EXIT_JOB,
                    ));
                    break;
                }
            }
        }
        let mut got_line = false;
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(line) => {
                got_line = true;
                let bare = line.trim_end_matches(['\n', '\r']);
                let mut taken = false;
                if let Some(k) = keeper.as_deref_mut() {
                    match k.take(bare) {
                        Ok(true) => taken = true,
                        Ok(false) => {}
                        Err(e) => {
                            abort = Some(e);
                            break;
                        }
                    }
                }
                if !taken {
                    collected.push_str(&line);
                    if echo {
                        show(&line);
                    }
                    if let Some(f) = log.as_deref_mut() {
                        let _ = f.write_all(line.as_bytes());
                        let _ = f.flush();
                    }
                }
                // No `continue`: a job that never stops printing must not keep the
                // signal and time checks below from running.
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if status.is_some() {
                    break;
                }
                // Output closed but the command still runs: keep polling
                // so the signal and time checks below still fire.
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if interruptible && let Some(sig) = signals.signalled() {
            abort = Some(Abort::new(format!("interrupted by signal {sig}"), 128 + sig));
            break;
        }
        if Instant::now() >= end {
            abort = Some(Abort::new(
                format!(
                    "`colab {}` exceeded {:.0} s",
                    args.first().map_or("?", String::as_str),
                    limit
                ),
                EXIT_TIME,
            ));
            break;
        }
        // The command is over: what it printed is still read to the end.
        if !got_line && exited_at.is_some_and(|t| t.elapsed() > Duration::from_millis(250)) {
            break;
        }
    }

    if abort.is_some() {
        if status.is_none() {
            kill_group(&child);
            let _ = child.kill();
            let _ = child.wait();
        }
    } else if status.is_none()
        && let Ok(s) = child.wait()
    {
        status = Some(s);
    }
    // Reader threads are left to end on their own: after a kill their
    // pipes close; a grandchild holding a pipe cannot block our exit.
    let code = status.map(|s| status_code(&s)).unwrap_or(EXIT_JOB);
    match abort {
        Some(e) => Err(e),
        None => Ok((code, collected)),
    }
}

fn balance(signals: &SignalWatch) -> Res<(Option<f64>, Option<f64>, String)> {
    let (code, out) = call(signals, &a(&["usage"]), 90.0, false, false, None, None)?;
    if code == 0 {
        Ok((parse_balance(&out), parse_rate(&out), out))
    } else {
        Ok((None, None, out))
    }
}

fn sessions(signals: &SignalWatch) -> Option<HashMap<String, (String, String)>> {
    let (code, out) = call(signals, &a(&["sessions"]), 90.0, false, false, None, None).ok()?;
    if code != 0 {
        return None;
    }
    Some(parse_sessions(&out))
}

fn a(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn parse_retry_seconds(raw: Option<&str>) -> Duration {
    raw.and_then(|v| v.parse::<f64>().ok())
        .and_then(|v| Duration::try_from_secs_f64(v).ok())
        .unwrap_or(Duration::from_secs(10))
}

fn retry_seconds() -> Duration {
    parse_retry_seconds(std::env::var("CAI_RETRY_SECONDS").ok().as_deref())
}

fn which(prog: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(prog);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(md) = candidate.metadata()
                    && md.permissions().mode() & 0o111 != 0
                {
                    return Some(candidate);
                }
            }
            #[cfg(not(unix))]
            return Some(candidate);
        }
    }
    None
}

/// Run a quiet helper with a timeout; return its exit code if it finished.
fn quiet_run(prog: &str, args: &[String], timeout_secs: f64) -> Option<i32> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let end = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.0));
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(status_code(&s)),
            Ok(None) => {
                if Instant::now() >= end {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// Second line of defence: a user timer that stops the session if we die.
fn arm_timer(name: &str, seconds: f64) -> Option<String> {
    let prog = which("systemd-run")?;
    let unit = format!("cai-colab-{name}");
    let me = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "caif".to_string());
    let args = vec![
        "--user".to_string(),
        "--collect".to_string(),
        format!("--unit={unit}"),
        format!("--on-active={}", seconds as i64),
        me,
        "colab".to_string(),
        "stop".to_string(),
        name.to_string(),
    ];
    match quiet_run(&prog.display().to_string(), &args, 30.0) {
        Some(0) => Some(unit),
        _ => None,
    }
}

fn disarm_timer(unit: &str) {
    let _ = quiet_run("systemctl", &a(&["--user", "stop", &format!("{unit}.timer")]), 30.0);
}

/// Parse `--with SRC[:DEST]`; DEST defaults to SRC's file name and may
/// name a path inside the job folder, but may not leave it.
fn parse_with_spec(spec: &str) -> Res<(PathBuf, String)> {
    let (source, target) = match spec.split_once(':') {
        Some((s, t)) if !t.is_empty() => (s, t.to_string()),
        _ => {
            let src_part = spec.split(':').next().unwrap_or(spec);
            let name = Path::new(src_part)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| Abort::new(format!("--with: no file name in {spec:?}"), EXIT_USAGE))?;
            (src_part, name)
        }
    };
    if source.is_empty() {
        return Err(Abort::new(format!("--with: no file in {spec:?}"), EXIT_USAGE));
    }
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&target).components() {
        match comp {
            Component::Normal(c) => parts.push(c.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => {
                return Err(Abort::new(
                    format!("--with: target {target:?} may not leave the job folder"),
                    EXIT_USAGE,
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(Abort::new(format!("--with: bad target in {spec:?}"), EXIT_USAGE));
    }
    Ok((PathBuf::from(source), parts.join("/")))
}

fn sorted_entries(dir: &Path) -> Res<Vec<PathBuf>> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| Abort::new(format!("cannot list {}: {e}", dir.display()), EXIT_JOB))?;
    for entry in rd {
        let entry = entry.map_err(|e| Abort::new(format!("cannot list {}: {e}", dir.display()), EXIT_JOB))?;
        entries.push(entry.path());
    }
    entries.sort();
    Ok(entries)
}

fn skip_in_archive(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().contains("__pycache__"))
        .unwrap_or(false)
}

/// Refuse symlinks and special files in anything we upload.
fn validate_tree(dir: &Path) -> Res<()> {
    for path in sorted_entries(dir)? {
        if skip_in_archive(&path) {
            continue;
        }
        let md = fs::symlink_metadata(&path)
            .map_err(|e| Abort::new(format!("cannot stat {}: {e}", path.display()), EXIT_JOB))?;
        if md.file_type().is_symlink() {
            return Err(Abort::new(
                format!("refusing symlink in job files: {}", path.display()),
                EXIT_USAGE,
            ));
        }
        if md.is_dir() {
            validate_tree(&path)?;
        } else if !md.is_file() {
            return Err(Abort::new(
                format!("refusing special file in job files: {}", path.display()),
                EXIT_USAGE,
            ));
        }
    }
    Ok(())
}

fn append_tree<W: Write>(builder: &mut tar::Builder<W>, src_dir: &Path, arc_dir: &Path) -> Res<()> {
    for path in sorted_entries(src_dir)? {
        if skip_in_archive(&path) {
            continue;
        }
        let name = path
            .file_name()
            .ok_or_else(|| Abort::new(format!("bad file name in {}", path.display()), EXIT_JOB))?;
        let arc = arc_dir.join(name);
        let md = fs::symlink_metadata(&path)
            .map_err(|e| Abort::new(format!("cannot stat {}: {e}", path.display()), EXIT_JOB))?;
        if md.file_type().is_symlink() {
            return Err(Abort::new(
                format!("refusing symlink in job files: {}", path.display()),
                EXIT_USAGE,
            ));
        }
        if md.is_dir() {
            builder
                .append_dir(&arc, &path)
                .map_err(|e| Abort::new(format!("cannot archive {}: {e}", path.display()), EXIT_JOB))?;
            append_tree(builder, &path, &arc)?;
        } else if md.is_file() {
            let mut f =
                File::open(&path).map_err(|e| Abort::new(format!("cannot read {}: {e}", path.display()), EXIT_JOB))?;
            builder
                .append_file(&arc, &mut f)
                .map_err(|e| Abort::new(format!("cannot archive {}: {e}", path.display()), EXIT_JOB))?;
        } else {
            return Err(Abort::new(
                format!("refusing special file in job files: {}", path.display()),
                EXIT_USAGE,
            ));
        }
    }
    Ok(())
}

fn build_archive_to<W: Write>(
    writer: W,
    archive: &Path,
    job: &Path,
    added: &[(PathBuf, String)],
    previous_out: Option<&Path>,
) -> Res<()> {
    let encoder = GzEncoder::new(writer, Compression::default());
    let mut builder = tar::Builder::new(encoder);
    append_tree(&mut builder, job, Path::new(""))?;
    for (source, target) in added {
        let mut f =
            File::open(source).map_err(|e| Abort::new(format!("cannot read {}: {e}", source.display()), EXIT_JOB))?;
        builder
            .append_file(target, &mut f)
            .map_err(|e| Abort::new(format!("cannot archive {}: {e}", source.display()), EXIT_JOB))?;
    }
    if let Some(prev) = previous_out {
        builder
            .append_dir("previous", prev)
            .map_err(|e| Abort::new(format!("cannot archive previous output: {e}"), EXIT_JOB))?;
        append_tree(&mut builder, prev, Path::new("previous"))?;
    }
    builder
        .into_inner()
        .and_then(GzEncoder::finish)
        .map_err(|e| Abort::new(format!("cannot finish {}: {e}", archive.display()), EXIT_JOB))?;
    Ok(())
}

fn build_archive(archive: &Path, job: &Path, added: &[(PathBuf, String)], previous_out: Option<&Path>) -> Res<()> {
    let file =
        File::create(archive).map_err(|e| Abort::new(format!("cannot create {}: {e}", archive.display()), EXIT_JOB))?;
    build_archive_to(file, archive, job, added, previous_out)
}

fn has_symlink_component(base: &Path, rel: &Path) -> bool {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(name) = comp else {
            continue;
        };
        cur.push(name);
        if let Ok(md) = fs::symlink_metadata(&cur)
            && md.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

/// Unpack downloaded results into `result`. Paths may not leave `result`
/// and links (or any non-regular entry) are refused. Results are
/// untrusted data: we only ever write plain files and folders.
fn extract_results(archive_path: &Path, result: &Path) -> Result<(), String> {
    let base = fs::canonicalize(result).map_err(|e| format!("cannot resolve {}: {e}", result.display()))?;
    let file = File::open(archive_path).map_err(|e| format!("cannot open {}: {e}", archive_path.display()))?;
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let entries = archive
        .entries()
        .map_err(|e| format!("cannot read results archive: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("cannot read results archive: {e}"))?;
        let entry_type = entry.header().entry_type();
        if entry_type != tar::EntryType::Regular && entry_type != tar::EntryType::Directory {
            return Err(format!(
                "refusing link or special entry {:?} in downloaded results",
                entry.path().map(|p| p.display().to_string()).unwrap_or_default()
            ));
        }
        let raw = entry
            .path()
            .map_err(|e| format!("cannot read a path in the results archive: {e}"))?
            .into_owned();
        let mut rel = PathBuf::new();
        for comp in raw.components() {
            match comp {
                Component::Normal(c) => rel.push(c),
                Component::CurDir => {}
                _ => {
                    return Err(format!(
                        "refusing unsafe path {:?} in downloaded results: paths may not leave the output folder",
                        raw.display()
                    ));
                }
            }
        }
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = base.join(&rel);
        if has_symlink_component(&base, &rel) {
            return Err(format!(
                "refusing path through a link in downloaded results: {}",
                dest.display()
            ));
        }
        if entry_type == tar::EntryType::Directory {
            fs::create_dir_all(&dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            if dest.is_dir() {
                return Err(format!(
                    "refusing to overwrite a folder with a file from the results: {}",
                    dest.display()
                ));
            }
            let mut out = File::create(&dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
            io::copy(&mut entry, &mut out).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
        }
    }
    Ok(())
}

/// Put what the round cost next to what it produced: the measurement.
fn add_cost(path: &Path, held: f64, rate: Option<f64>, start_units: f64, end_units: Option<f64>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(mut summary) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(obj) = summary.as_object_mut() else {
        return;
    };
    let num = |key: &str| obj.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let tokens = num("tokens_in") + num("tokens_out");
    let units = rate.map(|r| r * held / 3600.0);
    let round = |v: f64, places: f64| (v * places).round() / places;
    obj.insert("held_seconds".to_string(), serde_json::json!(round(held, 10.0)));
    obj.insert("usage_rate".to_string(), serde_json::json!(rate));
    obj.insert(
        "units_estimate".to_string(),
        match units {
            Some(u) => serde_json::json!(round(u, 1000.0)),
            None => serde_json::Value::Null,
        },
    );
    obj.insert(
        "balance_difference".to_string(),
        match end_units {
            Some(end) => serde_json::json!(round(start_units - end, 1000.0)),
            None => serde_json::Value::Null,
        },
    );
    obj.insert(
        "tokens_per_unit".to_string(),
        match units {
            Some(u) if u > 0.0 => serde_json::json!((tokens / u).round() as i64),
            _ => serde_json::Value::Null,
        },
    );
    let _ = fs::write(path, format!("{summary}\n"));
}

struct Run {
    name: String,
    gpu: String,
    minutes: f64,
    max_units: Option<f64>,
    result: PathBuf,
    archive: PathBuf,
    keeper: Keeper,
    deadline: Instant,
    before: HashMap<String, (String, String)>,
    start_units: f64,
    rate: Option<f64>,
    requested: bool,
    confirmed: bool,
    released: bool,
    exec_started: bool,
    finished: bool,
    started: Option<Instant>,
    timer: Option<String>,
}

impl Run {
    /// Seconds left, capped; an error when the signal or the hard limit hit.
    fn left(&self, signals: &SignalWatch, cap: f64) -> Res<f64> {
        if let Some(sig) = signals.signalled() {
            return Err(Abort::new(format!("interrupted by signal {sig}"), 128 + sig));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now()).as_secs_f64();
        if remaining <= 0.0 {
            return Err(Abort::new(
                format!("hard time limit of {} min reached", self.minutes),
                EXIT_TIME,
            ));
        }
        Ok(cap.min(remaining))
    }

    fn attempt(&mut self, signals: &SignalWatch) -> Res<()> {
        self.left(signals, f64::INFINITY)?;
        self.timer = arm_timer(&self.name, self.minutes * 60.0 + 600.0);
        if self.timer.is_some() {
            say("backup timer armed");
        } else {
            say("backup timer NOT armed (no systemd user session)");
        }
        let limit = self.left(signals, 300.0)?;
        say(&format!("requesting one {} as session {}", self.gpu, self.name));
        self.requested = true;
        self.started = Some(Instant::now());
        // Not interruptible: cutting this off could leave a runtime nobody knows of.
        let (rc, _) = call(
            signals,
            &[
                "new".to_string(),
                "-s".to_string(),
                self.name.clone(),
                "--gpu".to_string(),
                self.gpu.clone(),
            ],
            limit,
            false,
            true,
            None,
            None,
        )?;
        if rc != 0 {
            return Err(Abort::new("no GPU was allocated", EXIT_JOB));
        }
        self.confirmed = true;
        self.left(signals, f64::INFINITY)?;
        let (_, rate, usage_text) = balance(signals)?;
        show(&usage_text);
        self.rate = rate;
        if let Some(max_units) = self.max_units {
            if let Some(rate) = self.rate.filter(|r| *r > 0.0)
                && let Some(started) = self.started
            {
                // A huge number of seconds would panic here, with the GPU already running.
                if let Some(capped) = Duration::try_from_secs_f64(max_units / rate * 3600.0)
                    .ok()
                    .and_then(|time| started.checked_add(time))
                    .filter(|capped| *capped < self.deadline)
                {
                    self.deadline = capped;
                    say(&format!(
                        "{max_units} units at {rate}/h: limit is now {:.1} min",
                        (self.deadline - started).as_secs_f64() / 60.0
                    ));
                }
            } else {
                say(&format!(
                    "WARNING: usage rate unknown; cannot enforce --max-units {max_units}"
                ));
            }
        }

        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.result.join("job.log"))
            .map_err(|e| Abort::new(format!("cannot open job.log: {e}"), EXIT_JOB))?;
        let upload_limit = self.left(signals, 300.0)?;
        let (rc, _) = call(
            signals,
            &[
                "upload".to_string(),
                "-s".to_string(),
                self.name.clone(),
                self.archive.display().to_string(),
                "content/job.tar.gz".to_string(),
            ],
            upload_limit,
            true,
            true,
            None,
            None,
        )?;
        if rc != 0 {
            return Err(Abort::new("upload failed", EXIT_JOB));
        }
        let seconds = self.left(signals, f64::INFINITY)?;
        // The job is stopped on the runtime a little early, to leave time to fetch.
        let grace = (seconds * 0.1).clamp(2.0, 60.0);
        let remote = ((seconds - grace) as i64).max(1);
        let stub = self.result.join("stub.py");
        fs::write(&stub, REMOTE_STUB.replace("{seconds}", &remote.to_string()))
            .map_err(|e| Abort::new(format!("cannot write stub.py: {e}"), EXIT_JOB))?;
        self.exec_started = true;
        let exec_limit = self.left(signals, f64::INFINITY)?;
        let (rc, out) = call(
            signals,
            &[
                "exec".to_string(),
                "-s".to_string(),
                self.name.clone(),
                "-f".to_string(),
                stub.display().to_string(),
                "--timeout".to_string(),
                (exec_limit as i64).max(1).to_string(),
            ],
            exec_limit,
            true,
            true,
            Some(&mut log),
            Some(&mut self.keeper),
        )?;
        drop(log);
        let marks = exit_lines_marks(&out);
        if rc != 0 || marks.is_empty() {
            return Err(Abort::new("the job did not finish on the runtime", EXIT_JOB));
        }
        let fetched = self.result.join("out.tar.gz");
        let remaining = self.deadline.saturating_duration_since(Instant::now()).as_secs_f64();
        let (rc, _) = call(
            signals,
            &[
                "download".to_string(),
                "-s".to_string(),
                self.name.clone(),
                "content/out.tar.gz".to_string(),
                fetched.display().to_string(),
            ],
            remaining.max(60.0),
            true,
            true,
            None,
            None,
        )?;
        if rc != 0 {
            return Err(Abort::new("download failed", EXIT_JOB));
        }
        self.finished = true;
        extract_results(&fetched, &self.result).map_err(|e| Abort::new(e, EXIT_JOB))?;
        let last = marks[marks.len() - 1];
        if last == 124 || last == 137 {
            return Err(Abort::new(
                "the job reached the time limit; partial output fetched",
                EXIT_TIME,
            ));
        }
        if last != 0 {
            return Err(Abort::new(format!("job.py exited with {last}"), EXIT_JOB));
        }
        say(&format!("output in {}", self.result.display()));
        Ok(())
    }

    /// The job did not finish: take the runtime's copy of what it handed over.
    fn fetch_partial(&mut self, signals: &SignalWatch) {
        let kept_files: Vec<(String, bool)> = self
            .keeper
            .files
            .iter()
            .map(|(name, &keep)| (name.clone(), keep))
            .collect();
        for (kept, keep) in kept_files {
            let part = self.result.join(format!("{kept}.part"));
            let rc = match call(
                signals,
                &[
                    "download".to_string(),
                    "-s".to_string(),
                    self.name.clone(),
                    format!("content/out/{kept}"),
                    part.display().to_string(),
                ],
                60.0,
                false,
                false,
                None,
                None,
            ) {
                Ok((rc, _)) => Some(rc),
                Err(e) => {
                    say(&e.message);
                    None
                }
            };
            let local = self.keeper.out.join(&kept);
            if rc == Some(0) && part.is_file() {
                let take = if keep {
                    let count = |p: &Path| {
                        fs::read(p)
                            .map(|b| b.iter().filter(|&&c| c == b'\n').count())
                            .unwrap_or(0)
                    };
                    count(&part) >= count(&local)
                } else {
                    fs::metadata(&part).is_ok_and(|m| m.len() > 0)
                };
                if take && fs::rename(&part, &local).is_ok() {
                    say(&format!("fetched partial {kept}"));
                }
            }
            let _ = fs::remove_file(&part);
        }
    }

    /// End our runtime and verify that it is gone. True when verified.
    fn release(&self, signals: &SignalWatch) -> bool {
        for attempt in 1..=3 {
            say(&format!("releasing session {} (attempt {attempt})", self.name));
            if let Err(e) = call(signals, &a(&["stop", "-s", &self.name]), 120.0, false, true, None, None) {
                say(&e.message);
            }
            let mut now = sessions(signals);
            match &now {
                None => say("could not list sessions"),
                Some(map) => {
                    let mut ours: Vec<String> = map
                        .iter()
                        .filter(|(_, (n, _))| *n == self.name)
                        .map(|(e, _)| e.clone())
                        .collect();
                    // An allocation that was cut short has no local name ("?").
                    if !self.confirmed {
                        let orphans: Vec<String> = map
                            .iter()
                            .filter(|(endpoint, (n, hw))| {
                                n == "?" && *hw == self.gpu && !self.before.contains_key(*endpoint)
                            })
                            .map(|(e, _)| e.clone())
                            .collect();
                        for endpoint in &orphans {
                            say(&format!("releasing unnamed runtime {endpoint} left by the request"));
                            if let Err(e) = call(signals, &a(&["stop", "-s", endpoint]), 120.0, false, true, None, None)
                            {
                                say(&e.message);
                            }
                        }
                        if !orphans.is_empty() {
                            now = sessions(signals);
                            let still = match &now {
                                None => orphans.clone(),
                                Some(m2) => orphans.iter().filter(|e| m2.contains_key(*e)).cloned().collect(),
                            };
                            ours.extend(still);
                        }
                    }
                    if now.is_some() && ours.is_empty() {
                        say("released (verified: not in the session list)");
                        return true;
                    }
                }
            }
            std::thread::sleep(retry_seconds());
        }
        false
    }
}

fn fail_usage(message: &str) -> i32 {
    say(&format!("FAILED: {message}"));
    EXIT_USAGE
}

pub fn run(args: RunArgs) -> i32 {
    let signals = SignalWatch::install();

    let go = args.go.trim().to_string();
    if go.is_empty() {
        eprintln!(
            "REFUSED: nothing is booked without a person's explicit go for this very run.\n\
             Pass --go \"<their words, date>\" for this run only; the same words are never accepted twice."
        );
        return EXIT_USAGE;
    }
    let gpu = args.gpu.trim().to_ascii_uppercase();
    if !GPUS.contains(&gpu.as_str()) {
        eprintln!("invalid --gpu {:?}: expected one of {}", args.gpu, GPUS.join(", "));
        return EXIT_USAGE;
    }
    if !args.max_minutes.is_finite() || args.max_minutes <= 0.0 || args.max_minutes > 720.0 {
        eprintln!("--max-minutes must be above 0 and at most 720");
        return EXIT_USAGE;
    }
    if let Some(u) = args.max_units
        && (!u.is_finite() || u <= 0.0)
    {
        eprintln!("--max-units must be above 0");
        return EXIT_USAGE;
    }
    if !args.job.join("job.py").is_file() {
        return fail_usage(&format!("{} has no job.py", args.job.display()));
    }
    let mut added: Vec<(PathBuf, String)> = Vec::new();
    for spec in &args.with {
        let (source, target) = match parse_with_spec(spec) {
            Ok(pair) => pair,
            Err(e) => return fail_usage(&e.message),
        };
        if !source.is_file() {
            return fail_usage(&format!("--with: no file {}", source.display()));
        }
        added.push((source, target));
    }
    if let Err(e) = validate_tree(&args.job) {
        return fail_usage(&e.message);
    }
    if let Some(out) = &args.out {
        match fs::symlink_metadata(out) {
            Ok(md) if md.file_type().is_symlink() => {
                return fail_usage(&format!("refusing symlink for --out: {}", out.display()));
            }
            Ok(md) if !md.is_dir() => {
                return fail_usage(&format!("--out {} is not a folder", out.display()));
            }
            Ok(_) => {
                let prev = out.join("out");
                match fs::symlink_metadata(&prev) {
                    Ok(pmd) if pmd.file_type().is_symlink() => {
                        return fail_usage(&format!("refusing symlink in previous output: {}", prev.display()));
                    }
                    Ok(pmd) if !pmd.is_dir() => {
                        return fail_usage(&format!("{} is not a folder", prev.display()));
                    }
                    Ok(_) => {
                        if let Err(e) = validate_tree(&prev) {
                            return fail_usage(&e.message);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return fail_usage(&format!("cannot stat {}: {e}", prev.display())),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return fail_usage(&format!("cannot stat {}: {e}", out.display())),
        }
    }

    // Journal first: this go is spent from here on, whatever happens next,
    // and a go that cannot be journalled books nothing at all.
    let entry = serde_json::json!({
        "time": utc_timestamp(now_secs()),
        "gpu": gpu,
        "max_minutes": args.max_minutes,
        "job": args.job.display().to_string(),
        "go": go,
    });
    let spent = journal_path()
        .ok_or_else(|| "no place for the journal: HOME is not set".to_string())
        .and_then(|path| journal_spend(&path, &go, &entry.to_string()));
    match spent {
        Ok(true) => {}
        Ok(false) => {
            eprintln!(
                "REFUSED: this go was already used for an earlier run; a go counts for one run only and is never accepted a second time"
            );
            return EXIT_USAGE;
        }
        Err(e) => {
            eprintln!("REFUSED: {e}; nothing is requested");
            return EXIT_REFUSED;
        }
    }

    let name = session_name();
    let stamp = utc_stamp(now_secs());
    let result = match &args.out {
        Some(out) => out.clone(),
        None => {
            let job_name = args
                .job
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "job".to_string());
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            cwd.join("results").join(format!("{job_name}-{stamp}-{}", &name[4..]))
        }
    };
    if let Err(e) = fs::create_dir_all(&result) {
        return fail_usage(&format!("cannot create {}: {e}", result.display()));
    }
    let _ = fs::remove_file(result.join("round.json"));
    let previous = result.join("out");
    let archive = result.join("job.tar.gz");
    let previous_arg = previous.is_dir().then_some(previous.as_path());
    if let Err(e) = build_archive(&archive, &args.job, &added, previous_arg) {
        say(&format!("FAILED: {}", e.message));
        return e.code;
    }

    let deadline = Instant::now() + Duration::from_secs_f64(args.max_minutes * 60.0);
    let mut run = Run {
        name: name.clone(),
        gpu: gpu.clone(),
        minutes: args.max_minutes,
        max_units: args.max_units,
        result: result.clone(),
        archive,
        keeper: Keeper::new(result.join("out")),
        deadline,
        before: HashMap::new(),
        start_units: 0.0,
        rate: None,
        requested: false,
        confirmed: false,
        released: false,
        exec_started: false,
        finished: false,
        started: None,
        timer: None,
    };

    let (start_units, _, text) = match balance(&signals) {
        Ok(pair) => pair,
        Err(e) => {
            say(&format!("FAILED: {}", e.message));
            return e.code;
        }
    };
    let Some(start_units) = start_units else {
        show(&text);
        say("FAILED: cannot read the unit balance; sign in with: caif colab login");
        return EXIT_REFUSED;
    };
    run.start_units = start_units;
    say(&format!("balance before: {start_units:.2} compute units"));
    if start_units <= 0.0 {
        say("FAILED: no compute units: not requesting a GPU (free-tier rules would apply)");
        return EXIT_REFUSED;
    }
    let Some(before) = sessions(&signals) else {
        say("FAILED: cannot list sessions; not requesting a GPU");
        return EXIT_REFUSED;
    };
    run.before = before;

    let mut code = match run.attempt(&signals) {
        Ok(()) => 0,
        Err(e) => {
            say(&format!("FAILED: {}", e.message));
            e.code
        }
    };

    // Finally: partial output, release, timer, balance, and the round file.
    let mut held = 0.0;
    if run.exec_started && !run.finished {
        run.fetch_partial(&signals);
    }
    if run.requested {
        run.released = run.release(&signals);
        if let Some(started) = run.started {
            held = started.elapsed().as_secs_f64();
        }
        say(&format!("runtime held for about {held:.0} s"));
    }
    if run.timer.is_some() && (run.released || !run.requested) {
        disarm_timer(run.timer.as_deref().unwrap_or_default());
    }
    let end_units = balance(&signals).ok().and_then(|(v, _, _)| v);
    match end_units {
        Some(end) => say(&format!(
            "balance after: {end:.2}; difference {:.2} units (Google may book usage late)",
            start_units - end
        )),
        None => say("balance after: unknown"),
    }
    if run.requested {
        add_cost(
            &result.join("out").join("summary.json"),
            held,
            run.rate,
            start_units,
            end_units,
        );
    }
    let round = serde_json::json!({
        "gpu_requested": gpu,
        "held_seconds": (held * 10.0).round() / 10.0,
        "usage_rate": run.rate,
        "balance_before": start_units,
        "balance_after": end_units,
        "exit_code": code,
        "released": run.released || !run.requested,
    });
    let _ = fs::write(result.join("round.json"), format!("{round}\n"));

    if run.requested && !run.released {
        say(&format!(
            "WARNING: session {name} may STILL BE RUNNING and using units."
        ));
        say(&format!("  retry: caif colab stop {name}"));
        say("  check: caif colab sessions, or https://colab.research.google.com (Runtime > Manage sessions)");
        return EXIT_NOT_RELEASED;
    }
    code = code.clamp(0, 255);
    code
}

/// Run the tool in the foreground for the pass-through commands. The tool
/// has no login command of its own: signed-out, `usage` starts the sign-in
/// flow and prints the balance once done, so login forwards to usage with
/// the terminal attached (the sign-in code can be pasted), as the Python
/// version did.
fn passthrough(tool_args: &[&str], inherit_stdin: bool, timeout_secs: f64) -> i32 {
    let signals = SignalWatch::install();
    let mut cmd = Command::new(colab_bin());
    cmd.args(tool_args);
    if inherit_stdin {
        cmd.stdin(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    colab_command(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("caif: cannot run {}: {e}", colab_bin().display());
            return EXIT_JOB;
        }
    };
    let end = Instant::now() + Duration::from_secs_f64(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status_code(&status);
                return if code < 0 { 128 - code } else { code.clamp(0, 255) };
            }
            Ok(None) => {
                if let Some(sig) = signals.signalled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return 128 + sig;
                }
                if Instant::now() >= end {
                    let _ = child.kill();
                    let _ = child.wait();
                    return EXIT_TIME;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                eprintln!("caif: cannot wait for {}: {e}", colab_bin().display());
                return EXIT_JOB;
            }
        }
    }
}

pub fn usage() -> i32 {
    passthrough(&["usage"], false, 90.0)
}

pub fn sessions_cmd() -> i32 {
    passthrough(&["sessions"], false, 90.0)
}

pub fn login() -> i32 {
    passthrough(&["usage"], true, 600.0)
}

pub fn logout() -> i32 {
    passthrough(&["logout"], true, 90.0)
}

pub fn stop(name: &str) -> i32 {
    if name.is_empty() || name.starts_with('-') {
        eprintln!("usage: caif colab stop NAME");
        return EXIT_USAGE;
    }
    let signals = SignalWatch::install();
    if let Err(e) = call(&signals, &a(&["stop", "-s", name]), 120.0, true, true, None, None) {
        say(&e.message);
    }
    match sessions(&signals) {
        Some(map) if !map.iter().any(|(endpoint, (n, _))| endpoint == name || n == name) => {
            say("not in the session list");
            0
        }
        _ => {
            say("NOT verified as released");
            EXIT_NOT_RELEASED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_balance_and_rate() {
        let text = "Current balance: 200.00 compute units\nUsage rate: 1.50/hr\n";
        assert_eq!(parse_balance(text), Some(200.0));
        assert_eq!(parse_rate(text), Some(1.5));
        assert_eq!(parse_rate("Usage rate: 0.00/hr"), Some(0.0));
        assert_eq!(parse_rate("Usage rate: unknown/hr"), None);
        assert_eq!(parse_balance("Current balance: -3.5 units"), Some(-3.5));
        assert_eq!(parse_balance("Current balance: many units"), None);
        assert_eq!(parse_balance("nothing here"), None);
        assert_eq!(parse_rate("nothing here"), None);
    }

    #[test]
    fn parses_sessions() {
        let text = "[cai-1] ep-1 | Hardware: T4 | Shape: Standard\n\
                    [?] ep-2 | Hardware: L4\n\
                    [colab] No active sessions found on server.\n\
                    garbled line\n";
        let map = parse_sessions(text);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("ep-1").unwrap().0, "cai-1");
        assert_eq!(map.get("ep-2").unwrap().1, "L4");
        assert!(parse_sessions("").is_empty());
    }

    #[test]
    fn keeper_stores_keep_and_write_and_skips_other_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut keeper = Keeper::new(dir.path().join("out"));
        assert!(!keeper.take("hello").unwrap());
        assert!(!keeper.take("CAI-KEEP ../evil x").unwrap());
        assert!(!keeper.take("CAI-KEEP a/b x").unwrap());
        assert!(!keeper.take("CAI-KEEP -bad x").unwrap());
        assert!(keeper.take("CAI-WRITE a.txt first").unwrap());
        assert!(keeper.take("CAI-KEEP a.txt second").unwrap());
        // A file cut mid-line gets its newline before the append.
        fs::write(dir.path().join("out/b.txt"), "cut").unwrap();
        assert!(keeper.take("CAI-KEEP b.txt next").unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("out/a.txt")).unwrap(),
            "first\nsecond\n"
        );
        assert_eq!(fs::read_to_string(dir.path().join("out/b.txt")).unwrap(), "cut\nnext\n");
    }

    #[test]
    fn parses_with_specs_and_refuses_escapes() {
        let (src, dst) = parse_with_spec("tasks.jsonl").unwrap();
        assert_eq!(src, PathBuf::from("tasks.jsonl"));
        assert_eq!(dst, "tasks.jsonl");
        let (src, dst) = parse_with_spec("a/b.json:models/m.json").unwrap();
        assert_eq!(src, PathBuf::from("a/b.json"));
        assert_eq!(dst, "models/m.json");
        let (_, dst) = parse_with_spec("a/b.json:").unwrap();
        assert_eq!(dst, "b.json");
        for bad in ["x:../evil", "x:/abs", "x:a/../../evil", ":x"] {
            assert_eq!(parse_with_spec(bad).unwrap_err().code, EXIT_USAGE, "{bad}");
        }
    }

    #[test]
    fn journal_lookup_finds_used_gos_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookings.log");
        assert!(journal_spend(&path, "go one", "{\"go\":\"go one\"}").unwrap());
        assert!(!journal_spend(&path, "go one", "{\"go\":\"go one\"}").unwrap());
        assert!(journal_spend(&path, "go two", "{\"go\":\"go two\"}").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
        fs::write(&path, "not json\n").unwrap();
        assert!(journal_spend(&path, "go one", "{}").is_err());
    }

    #[test]
    fn two_runs_at_the_same_moment_cannot_use_one_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookings.log");
        let won: usize = std::thread::scope(|scope| {
            let runs: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| journal_spend(&path, "one go", "{\"go\":\"one go\"}").unwrap()))
                .collect();
            runs.into_iter().map(|run| usize::from(run.join().unwrap())).sum()
        });
        assert_eq!(won, 1);
    }

    #[test]
    fn exit_marks_parse() {
        assert_eq!(exit_lines_marks("noise\nCAI-EXIT 0\n"), vec![0]);
        assert_eq!(exit_lines_marks("CAI-EXIT -1\nCAI-EXIT 124\n"), vec![-1, 124]);
        assert!(exit_lines_marks("CAI-EXIT soon\n").is_empty());
    }

    // Hand-rolled tar writer for the tests: the tar builder refuses to
    // create the hostile entries (paths with `..`, links) we test against.
    fn make_tar(entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
        fn put(block: &mut [u8; 512], at: usize, bytes: &[u8]) {
            block[at..at + bytes.len()].copy_from_slice(bytes);
        }
        let mut raw: Vec<u8> = Vec::new();
        for (path, kind, data, link) in entries {
            let mut block = [0u8; 512];
            put(&mut block, 0, path.as_bytes());
            put(&mut block, 100, b"0000644\0");
            put(&mut block, 108, b"0000000\0");
            put(&mut block, 116, b"0000000\0");
            put(&mut block, 124, format!("{:011o}\0", data.len()).as_bytes());
            put(&mut block, 136, b"00000000000\0");
            put(&mut block, 148, b"        ");
            block[156] = match kind {
                tar::EntryType::Regular => b'0',
                tar::EntryType::Directory => b'5',
                tar::EntryType::Symlink => b'2',
                tar::EntryType::Link => b'1',
                _ => b'0',
            };
            if let Some(link) = link {
                put(&mut block, 157, link.as_bytes());
            }
            put(&mut block, 257, b"ustar\0");
            put(&mut block, 263, b"00");
            let sum: u32 = block.iter().map(|&b| b as u32).sum();
            put(&mut block, 148, format!("{sum:06o}\0 ").as_bytes());
            raw.extend_from_slice(&block);
            raw.extend_from_slice(data);
            let pad = (512 - data.len() % 512) % 512;
            raw.extend(std::iter::repeat_n(0, pad));
        }
        raw.extend(std::iter::repeat_n(0, 1024));
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap()
    }

    fn write_archive(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join("out.tar.gz");
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn extract_accepts_plain_results() {
        let dir = tempfile::tempdir().unwrap();
        let result = dir.path().join("result");
        fs::create_dir_all(&result).unwrap();
        let bytes = make_tar(&[
            ("out", tar::EntryType::Directory, b"", None),
            ("out/a.txt", tar::EntryType::Regular, b"hello\n", None),
            ("out/sub/b.txt", tar::EntryType::Regular, b"deep\n", None),
        ]);
        let archive = write_archive(dir.path(), &bytes);
        extract_results(&archive, &result).unwrap();
        assert_eq!(fs::read_to_string(result.join("out/a.txt")).unwrap(), "hello\n");
        assert_eq!(fs::read_to_string(result.join("out/sub/b.txt")).unwrap(), "deep\n");
    }

    #[test]
    fn extract_refuses_paths_that_leave_the_folder() {
        for (path, kind, link) in [
            ("../escape.txt", tar::EntryType::Regular, None),
            ("out/../../escape.txt", tar::EntryType::Regular, None),
            ("/tmp/escape.txt", tar::EntryType::Regular, None),
            ("out/link", tar::EntryType::Symlink, Some("/etc/passwd")),
            ("out/link2", tar::EntryType::Link, Some("out/a.txt")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let result = dir.path().join("result");
            fs::create_dir_all(&result).unwrap();
            let bytes = make_tar(&[(path, kind, b"x\n", link)]);
            let archive = write_archive(dir.path(), &bytes);
            let err = extract_results(&archive, &result).unwrap_err();
            assert!(err.contains("refusing"), "{path}: {err}");
            assert!(!dir.path().join("escape.txt").exists(), "{path}");
            assert!(!result.join("out/link").exists(), "{path}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn extract_refuses_symlink_without_creating_outside_dir() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        let result = dir.path().join("result");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&result).unwrap();
        std::os::unix::fs::symlink(&outside, result.join("link")).unwrap();
        let bytes = make_tar(&[("link/pwn/x.txt", tar::EntryType::Regular, b"bad\n", None)]);
        let archive = write_archive(dir.path(), &bytes);
        let err = extract_results(&archive, &result).unwrap_err();
        assert!(err.contains("refusing"), "{err}");
        assert!(!outside.join("pwn").exists());
    }

    #[test]
    fn retry_seconds_falls_back_on_overflow_and_parses_valid() {
        let fallback = Duration::from_secs(10);
        for bad in ["1e30", "-1", "nan", "inf", "bad"] {
            assert_eq!(parse_retry_seconds(Some(bad)), fallback, "{bad}");
        }
        assert_eq!(parse_retry_seconds(None), fallback);
        assert_eq!(parse_retry_seconds(Some("0")), Duration::ZERO);
        assert_eq!(parse_retry_seconds(Some("0.25")), Duration::from_millis(250));
        assert_eq!(parse_retry_seconds(Some("5")), Duration::from_secs(5));
    }

    #[test]
    fn build_archive_reports_gzip_finish_errors() {
        struct FailAfterHeader {
            written: usize,
        }
        impl Write for FailAfterHeader {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.written + buf.len() > 10 {
                    return Err(io::Error::other("disk full"));
                }
                self.written += buf.len();
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("job");
        fs::create_dir_all(&job).unwrap();
        fs::write(job.join("job.py"), "print('hi')\n").unwrap();
        let err =
            build_archive_to(FailAfterHeader { written: 0 }, Path::new("job.tar.gz"), &job, &[], None).unwrap_err();
        assert!(err.message.contains("cannot finish"), "{}", err.message);
        assert!(err.message.contains("disk full"), "{}", err.message);
    }

    #[test]
    fn build_archive_writes_valid_gzip_tar() {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("job");
        fs::create_dir_all(&job).unwrap();
        fs::write(job.join("job.py"), "print('hi')\n").unwrap();
        let archive_path = dir.path().join("job.tar.gz");
        build_archive(&archive_path, &job, &[], None).unwrap();
        let file = File::open(&archive_path).unwrap();
        let mut archive = tar::Archive::new(GzDecoder::new(file));
        let names: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect();
        assert!(names.iter().any(|n| n == "job.py"), "{names:?}");
    }

    #[test]
    fn add_cost_writes_the_measurement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("summary.json");
        fs::write(&path, r#"{"tokens_in": 100, "tokens_out": 50}"#).unwrap();
        add_cost(&path, 3600.0, Some(2.0), 200.0, Some(198.0));
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["held_seconds"], 3600.0);
        assert_eq!(v["usage_rate"], 2.0);
        assert_eq!(v["units_estimate"], 2.0);
        assert_eq!(v["balance_difference"], 2.0);
        assert_eq!(v["tokens_per_unit"], 75);
        add_cost(&path, 3600.0, Some(0.0), 200.0, None);
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["usage_rate"], 0.0);
        assert_eq!(v["units_estimate"], 0.0);
        assert_eq!(v["tokens_per_unit"], serde_json::Value::Null);
        assert_eq!(v["balance_difference"], serde_json::Value::Null);
        add_cost(&path, 3600.0, None, 200.0, None);
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["usage_rate"], serde_json::Value::Null);
        assert_eq!(v["units_estimate"], serde_json::Value::Null);
        assert_eq!(v["tokens_per_unit"], serde_json::Value::Null);
        assert_eq!(v["balance_difference"], serde_json::Value::Null);
    }

    #[test]
    fn timestamps_have_the_expected_shape() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp(0), "19700101-000000");
        let now = utc_timestamp(now_secs());
        assert_eq!(now.len(), 20, "{now}");
        assert!(now.ends_with('Z'));
    }
}
