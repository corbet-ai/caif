//! `caif colab` against a fake `colab` tool in a temporary directory.
//! No network, no sign-in, no GPU: the fake records every call it gets.

use std::fs;
use std::io::{Seek, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const FAKE_COLAB: &str = r#"#!/bin/sh
# Fake `colab` for tests. FAKE_DIR holds state; FAKE_* env picks the failure.
# Shell on purpose: cheap to start, so a run stays fast. Only `exec` needs
# Python, to run the stub the real program hands over.
d=$FAKE_DIR
cmd=$1; shift
if [ $# -gt 0 ]; then echo "$cmd $*" >> "$d/calls"; else echo "$cmd" >> "$d/calls"; fi
live=$d/live
name=""; gpu=""; file=""; src=""; dst=""
while [ $# -gt 0 ]; do
  case "$1" in
    -s) name=$2; shift 2;;
    --gpu) gpu=$2; shift 2;;
    -f) file=$2; shift 2;;
    --timeout) shift 2;;
    *) if [ -z "$src" ]; then src=$1; else dst=$1; fi; shift;;
  esac
done
case "$cmd" in
usage)
  if [ -n "${FAKE_USAGE_SLEEP:-}" ]; then exec sleep "$FAKE_USAGE_SLEEP"; fi
  if [ -n "${FAKE_NOLOGIN:-}" ]; then exit 1; fi
  if [ -s "$live" ] && [ "${FAKE_POST_USAGE:-}" = "fail" ]; then
    echo "Usage rate: ${FAKE_RATE:-1.50}/hr"
    exit 1
  fi
  echo "Current balance: ${FAKE_BALANCE:-200.00} compute units"
  if [ ! -s "$live" ] || [ "${FAKE_POST_USAGE:-}" != "no-rate" ]; then
    echo "Usage rate: ${FAKE_RATE:-0.00}/hr"
  fi
  echo "Active assignments: 0"
  ;;
sessions)
  if [ "${FAKE_SESSIONS:-}" = "fail" ]; then exit 1; fi
  seen=""
  if [ -f "$live" ]; then
    while IFS=' ' read -r nm ep hw rest; do
      [ -n "$nm" ] || continue
      seen=1
      echo "[$nm] $ep | Hardware: $hw | Shape: Standard | Variant: GPU"
    done < "$live"
  fi
  if [ -z "$seen" ]; then echo "[colab] No active sessions found on server."; fi
  ;;
new)
  if [ -n "${CAIF_COLAB_JOURNAL:-}" ]; then
    if [ -s "$CAIF_COLAB_JOURNAL" ]; then printf present > "$d/journal-at-new"; else printf absent > "$d/journal-at-new"; fi
  fi
  if [ "${FAKE_NEW:-ok}" = "refuse" ]; then exit 1; fi
  sname=$name
  if [ "${FAKE_NEW:-ok}" = "orphan" ]; then sname="?"; fi
  echo "$sname ep-$name $gpu" >> "$live"
  if [ "${FAKE_NEW:-ok}" = "orphan" ]; then exit 1; fi
  sleep "${FAKE_NEW_SLEEP:-0}"
  ;;
upload)
  if [ "${FAKE_UPLOAD:-}" = "fail" ]; then exit 1; fi
  mkdir -p "$d/content"
  cp "$src" "$d/$dst"
  ;;
exec)
  sleep "${FAKE_EXEC_SLEEP:-0}"
  if [ "${FAKE_EXEC:-}" = "fail" ]; then exit 7; fi
  if [ "${FAKE_EXEC:-}" = "reaped-keeper-fail" ]; then (sleep 0.05; echo "CAI-WRITE existing_dir payload") & exit 0; fi
  code=$(sed "s|/content|$d/content|g" "$file")
  if [ "${FAKE_HANG:-}" = "silent" ]; then
    python3 -I -c "$code" > "$d/exec-out.txt" 2>&1
  else
    python3 -I -c "$code"
  fi
  if [ -n "${FAKE_EVIL_OUT:-}" ]; then cp "$FAKE_EVIL_OUT" "$d/content/out.tar.gz"; fi
  if [ "${FAKE_HANG:-}" = "flood" ]; then while :; do echo noise; done; fi
  if [ -n "${FAKE_HANG:-}" ]; then
    if [ "$FAKE_HANG" = "silent" ]; then
      IFS= read -r first < "$d/content/out/answers.jsonl" || true
      printf 'CAI-KEEP answers.jsonl %s\n' "$first"
    fi
    sleep 60
  fi
  ;;
download)
  if [ "$src" = "content/out.tar.gz" ] && [ -n "${FAKE_DOWNLOAD_SLEEP:-}" ]; then exec sleep "$FAKE_DOWNLOAD_SLEEP"; fi
  cp "$d/$src" "$dst"
  ;;
stop)
  if [ "${FAKE_STOP:-}" = "fail" ]; then exit 1; fi
  tmp=$d/live.tmp; : > "$tmp"; found=""
  if [ -f "$live" ]; then
    while IFS=' ' read -r nm ep hw rest; do
      [ -n "$nm" ] || continue
      if [ "$nm" = "$name" ] || [ "$ep" = "$name" ]; then found=1; else echo "$nm $ep $hw" >> "$tmp"; fi
    done < "$live"
  fi
  if [ -z "$found" ]; then echo "not found"; exit 1; fi
  mv "$tmp" "$live"
  ;;
logout)
  if [ "${FAKE_LOGOUT:-}" = "sigkill" ]; then kill -9 $$; fi
  exit "${FAKE_LOGOUT_RC:-0}"
  ;;
esac
"#;

const FAKE_LOGGER: &str = "#!/bin/sh\necho \"$(basename $0) $*\" >> \"$FAKE_DIR/calls\"\nif [ \"$(basename $0)\" = \"systemd-run\" ] && [ -n \"${FAKE_TIMER_SLEEP:-}\" ]; then sleep \"$FAKE_TIMER_SLEEP\"; fi\n";

const DUMMY_JOB: &str = "\
import os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
open(os.path.join(out, 'result.txt'), 'w').write('ok\\n')
print('CAI-KEEP ghost.txt streamed-ghost', flush=True)
raise SystemExit(int(os.environ.get('FAKE_JOB_RC', '0')))
";

const PARTIAL_JOB: &str = "\
import os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
rows = ['{\"id\": \"a\"}', '{\"id\": \"b\"}', '{\"id\": \"c\"}']
with open(os.path.join(out, 'answers.jsonl'), 'w') as f:
    for r in rows:
        f.write(r + '\\n')
for r in rows:
    print('CAI-KEEP answers.jsonl ' + r, flush=True)
";

const CLEAR_ENV: &[&str] = &[
    "COLAB_BIN",
    "HOME",
    "XDG_STATE_HOME",
    "FAKE_NOLOGIN",
    "FAKE_BALANCE",
    "FAKE_RATE",
    "FAKE_NEW",
    "FAKE_NEW_SLEEP",
    "FAKE_EXEC",
    "FAKE_EXEC_SLEEP",
    "FAKE_HANG",
    "FAKE_STOP",
    "FAKE_SESSIONS",
    "FAKE_UPLOAD",
    "FAKE_JOB_RC",
    "FAKE_LOGOUT_RC",
    "FAKE_LOGOUT",
    "FAKE_EVIL_OUT",
    "FAKE_USAGE_SLEEP",
    "FAKE_POST_USAGE",
    "FAKE_DOWNLOAD_SLEEP",
    "FAKE_TIMER_SLEEP",
    "CAI_ENGINE",
    "CAI_FAKE_DELAY",
];

fn make_executable(path: &Path) {
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Where this machine has a program: not every system keeps them in /usr/bin.
fn on_path(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("this test needs {name} on PATH"))
}

struct Harness {
    _tmp: TempDir,
    dir: PathBuf,
    work: PathBuf,
    fake_bin: PathBuf,
    fake_bin_no_timer: PathBuf,
    state: PathBuf,
    journal: PathBuf,
    job: PathBuf,
}

impl Harness {
    fn new(job_code: &str) -> Harness {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        let work = dir.join("work");
        let fake_bin = dir.join("fake-bin");
        let state = dir.join("state");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&fake_bin).unwrap();
        fs::create_dir_all(&state).unwrap();
        let colab = fake_bin.join("colab");
        fs::write(&colab, FAKE_COLAB).unwrap();
        make_executable(&colab);
        for name in ["systemctl", "systemd-run"] {
            let p = fake_bin.join(name);
            fs::write(&p, FAKE_LOGGER).unwrap();
            make_executable(&p);
        }
        // So a test can run with PATH pointing at the fake bin alone.
        for name in ["python3", "timeout", "sleep", "cp", "mkdir", "sed", "mv"] {
            #[cfg(unix)]
            std::os::unix::fs::symlink(on_path(name), fake_bin.join(name)).unwrap();
        }
        // A second fake bin without systemd-run, for the unarmed-timer case.
        let fake_bin_no_timer = dir.join("fake-bin-no-timer");
        fs::create_dir_all(&fake_bin_no_timer).unwrap();
        fs::copy(&colab, fake_bin_no_timer.join("colab")).unwrap();
        make_executable(fake_bin_no_timer.join("colab").as_path());
        let ctl = fake_bin_no_timer.join("systemctl");
        fs::write(&ctl, FAKE_LOGGER).unwrap();
        make_executable(&ctl);
        for name in ["python3", "timeout", "sleep", "cp", "mkdir", "sed", "mv"] {
            #[cfg(unix)]
            std::os::unix::fs::symlink(on_path(name), fake_bin_no_timer.join(name)).unwrap();
        }
        let job = work.join("jobs").join("dummy");
        fs::create_dir_all(&job).unwrap();
        fs::write(job.join("job.py"), job_code).unwrap();
        Harness {
            _tmp: tmp,
            dir: dir.clone(),
            work,
            fake_bin,
            fake_bin_no_timer,
            state,
            journal: dir.join("journal").join("bookings.log"),
            job,
        }
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_caif"));
        cmd.args(args).current_dir(&self.work);
        cmd.env(
            "PATH",
            format!("{}:{}", self.fake_bin.display(), std::env::var("PATH").unwrap()),
        );
        cmd.env("CAIF_COLAB", self.fake_bin.join("colab"));
        cmd.env("CAIF_COLAB_JOURNAL", &self.journal);
        cmd.env("FAKE_DIR", &self.state);
        cmd.env("CAI_RETRY_SECONDS", "0");
        for name in CLEAR_ENV {
            cmd.env_remove(name);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(args, env).output().expect("run caif")
    }

    /// `caif colab run --go GO --max-minutes M [extra...] JOB`
    fn run_go(&self, go: &str, minutes: &str, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut args: Vec<String> = vec![
            "colab".into(),
            "run".into(),
            "--go".into(),
            go.into(),
            "--max-minutes".into(),
            minutes.into(),
        ];
        args.extend(extra.iter().map(|s| s.to_string()));
        args.push(self.job.display().to_string());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&refs, env)
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.state.join("calls")).unwrap_or_default()
    }

    fn live(&self) -> String {
        fs::read_to_string(self.state.join("live")).unwrap_or_default()
    }

    fn write_live(&self, text: &str) {
        fs::write(self.state.join("live"), text).unwrap();
    }

    fn journal_text(&self) -> String {
        fs::read_to_string(&self.journal).unwrap_or_default()
    }

    fn default_result(&self) -> PathBuf {
        let results = self.work.join("results");
        let mut dirs: Vec<PathBuf> = fs::read_dir(&results)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        assert_eq!(dirs.len(), 1, "expected one result folder in {results:?}");
        dirs.pop().unwrap()
    }

    fn signalled(&self, sig: &str, number: i32, go: &str, minutes: &str, env: &[(&str, &str)]) -> String {
        let out_path = self.state.join(format!("signal-{sig}.log"));
        let mut log = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&out_path)
            .unwrap();
        let _ = log.seek(std::io::SeekFrom::Start(0));
        let stdout: Stdio = log.try_clone().unwrap().into();
        let stderr: Stdio = log.into();
        let out_dir = self.dir.join(format!("sig-out-{sig}"));
        let args = [
            "colab",
            "run",
            "--go",
            go,
            "--max-minutes",
            minutes,
            "--out",
            out_dir.to_str().unwrap(),
            self.job.to_str().unwrap(),
        ];
        let mut child = self
            .command(&args, env)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .expect("spawn caif");
        let marker = if env.iter().any(|(k, _)| *k == "FAKE_NEW_SLEEP") {
            "new -s"
        } else if env.iter().any(|(k, _)| *k == "FAKE_DOWNLOAD_SLEEP") {
            "download -s"
        } else {
            "exec -s"
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.calls().contains(marker) {
            assert!(
                Instant::now() < deadline,
                "take-off marker {marker} never appeared; calls: {}",
                self.calls()
            );
            if let Ok(Some(_)) = child.try_wait() {
                panic!("caif exited before {marker}: {}", self.calls());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let kill = |child: &Child| {
            let _ = Command::new("kill")
                .args([format!("-{sig}"), child.id().to_string()])
                .status();
        };
        kill(&child);
        std::thread::sleep(Duration::from_millis(300));
        if matches!(child.try_wait(), Ok(None)) {
            kill(&child); // a second signal must not skip the release
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) => {
                    assert!(Instant::now() < deadline, "caif did not exit after {sig}");
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => panic!("cannot wait: {e}"),
            }
        };
        assert_eq!(status.code(), Some(128 + number), "calls: {}", self.calls());
        fs::read_to_string(&out_path).unwrap_or_default()
    }
}

use std::fs::OpenOptions;
use std::process::Child;

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// Hand-rolled tar writer: the tar builder refuses the hostile entries.
fn make_tar(entries: &[(&str, u8, &[u8], Option<&str>)]) -> Vec<u8> {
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
        block[156] = *kind;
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
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn success_books_once_releases_and_journals_first() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("owner said go on 2026-12-27", "1", &["--gpu", "L4"], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    let result = h.default_result();
    assert_eq!(fs::read_to_string(result.join("out/result.txt")).unwrap(), "ok\n");
    // Handed-over lines are stored, not shown and not logged as job output.
    assert_eq!(
        fs::read_to_string(result.join("out/ghost.txt")).unwrap(),
        "streamed-ghost\n"
    );
    assert!(!stdout.contains("CAI-KEEP"), "{stdout}");
    let job_log = fs::read_to_string(result.join("job.log")).unwrap();
    assert!(!job_log.contains("CAI-KEEP"), "{job_log}");
    // The journal existed before the GPU was requested.
    assert_eq!(fs::read_to_string(h.state.join("journal-at-new")).unwrap(), "present");
    let calls = h.calls();
    assert!(calls.contains("new -s"), "{calls}");
    assert!(calls.contains("--gpu L4"), "{calls}");
    assert!(calls.contains("systemd-run --user"), "{calls}");
    assert!(calls.contains("--on-active=660"), "{calls}");
    assert!(calls.contains("colab stop cai-"), "{calls}");
    assert!(calls.contains("systemctl --user stop cai-colab-"), "{calls}");
    assert!(calls.contains(".timer"), "{calls}");
    assert!(!calls.contains("content/out/ghost.txt"), "{calls}");
    assert_eq!(h.live(), "", "{stdout}");
    assert!(stdout.contains("difference 0.00"), "{stdout}");
    let line = h.journal_text();
    let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(v["go"], "owner said go on 2026-12-27");
    assert_eq!(v["gpu"], "L4");
    assert_eq!(v["max_minutes"], 1.0);
    assert!(v["job"].as_str().unwrap().ends_with("dummy"), "{v}");
    assert_eq!(v["time"].as_str().unwrap().len(), 20, "{v}");
    let round: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(result.join("round.json")).unwrap()).unwrap();
    assert_eq!(round["released"], true);
    assert_eq!(round["exit_code"], 0);
    assert_eq!(round["gpu_requested"], "L4");
    assert_eq!(round["balance_before"], 200.0);
}

#[test]
fn default_gpu_and_tool_found_on_path() {
    let h = Harness::new(DUMMY_JOB);
    // Empty CAIF_COLAB counts as unset: the fake on PATH is used.
    let out = h.run_go("go by path words", "1", &[], &[("CAIF_COLAB", "")]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    assert!(h.calls().contains("--gpu T4"), "{}", h.calls());
}

#[test]
fn short_go_is_accepted() {
    let h = Harness::new(DUMMY_JOB);
    let outdir = h.dir.join("short-out");
    let out = h.run_go("yes", "1", &["--out", outdir.to_str().unwrap()], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out).0);
    assert!(outdir.join("out/result.txt").is_file());
}

#[test]
fn missing_go_refused_exit2_nothing_asked() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run(&["colab", "run", "--max-minutes", "1", h.job.to_str().unwrap()], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(2), "{stdout} {stderr}");
    assert!(stderr.contains("go"), "{stderr}");
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
}

#[test]
fn empty_go_refused_exit2_nothing_asked() {
    let h = Harness::new(DUMMY_JOB);
    for go in ["", "   "] {
        let out = h.run_go(go, "1", &[], &[]);
        assert_eq!(out.status.code(), Some(2), "{go:?}: {}", text(&out).1);
    }
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
}

#[test]
fn same_go_never_accepted_twice_but_new_go_works() {
    let h = Harness::new(DUMMY_JOB);
    let outdir = h.dir.join("dup-out");
    let extra = ["--out", outdir.to_str().unwrap()];
    let first = h.run_go("words for this run 2026-12-27", "1", &extra, &[]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first).0);
    let calls_before = h.calls();
    let second = h.run_go("  words for this run 2026-12-27  ", "1", &extra, &[]);
    let (_, stderr) = text(&second);
    assert_eq!(second.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("already used"), "{stderr}");
    assert_eq!(h.calls(), calls_before, "a refused go asks nothing");
    let third = h.run_go("different words for a new run", "1", &extra, &[]);
    assert_eq!(third.status.code(), Some(0), "{}", text(&third).0);
    assert_eq!(h.journal_text().lines().count(), 2);
}

#[test]
fn unwritable_journal_books_nothing() {
    let h = Harness::new(DUMMY_JOB);
    let blocker = h.dir.join("blocker");
    fs::write(&blocker, "a file, not a folder").unwrap();
    let bad_journal = blocker.join("bookings.log");
    let out = h.run_go(
        "go with a broken journal path",
        "1",
        &[],
        &[("CAIF_COLAB_JOURNAL", bad_journal.to_str().unwrap())],
    );
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    assert!(stderr.contains("journal"), "{stderr}");
    assert_eq!(h.calls(), "");
    assert_eq!(h.live(), "");
}

#[test]
fn journal_default_lives_under_home_state() {
    let h = Harness::new(DUMMY_JOB);
    let home = h.dir.join("home");
    let out = h.run_go(
        "go with the default journal place",
        "1",
        &[],
        &[("CAIF_COLAB_JOURNAL", ""), ("HOME", home.to_str().unwrap())],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out).0);
    let default_journal = home.join(".local/state/caif/colab/bookings.log");
    assert!(default_journal.is_file(), "{}", default_journal.display());
    assert!(
        fs::read_to_string(&default_journal)
            .unwrap()
            .contains("go with the default journal place")
    );
}

#[test]
fn zero_balance_books_no_gpu() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go with zero balance words", "1", &[], &[("FAKE_BALANCE", "0.00")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(4), "{stdout}");
    assert!(!h.calls().contains("new -s"), "{}", h.calls());
    // The go was journalled before the balance was even read.
    assert!(h.journal_text().contains("go with zero balance words"));
}

#[test]
fn unreadable_balance_books_no_gpu() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go with unreadable balance", "1", &[], &[("FAKE_NOLOGIN", "1")]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out).0);
    assert!(!h.calls().contains("new -s"), "{}", h.calls());
}

#[test]
fn unreadable_sessions_books_no_gpu() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go with unreadable sessions", "1", &[], &[("FAKE_SESSIONS", "fail")]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out).0);
    assert!(!h.calls().contains("new -s"), "{}", h.calls());
}

#[test]
fn max_minutes_is_required_and_bounded() {
    let h = Harness::new(DUMMY_JOB);
    let missing = h.run(
        &[
            "colab",
            "run",
            "--go",
            "go without a limit words",
            h.job.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing).1);
    assert!(text(&missing).1.contains("max-minutes"));
    for bad in ["0", "-1", "721"] {
        let out = h.run_go("go with a bad limit words", bad, &[], &[]);
        assert_eq!(out.status.code(), Some(2), "{bad}: {}", text(&out).1);
    }
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
    // The right case works.
    let ok = h.run_go("go with a good limit words", "1", &[], &[]);
    assert_eq!(ok.status.code(), Some(0), "{}", text(&ok).0);
}

#[test]
fn invalid_gpu_refused_lowercase_gpu_works() {
    let h = Harness::new(DUMMY_JOB);
    let bad = h.run_go("go with a bad gpu words", "1", &["--gpu", "X99"], &[]);
    assert_eq!(bad.status.code(), Some(2), "{}", text(&bad).1);
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
    let ok = h.run_go("go with a lowercase gpu", "1", &["--gpu", "l4"], &[]);
    assert_eq!(ok.status.code(), Some(0), "{}", text(&ok).0);
    assert!(h.calls().contains("--gpu L4"), "{}", h.calls());
}

#[test]
fn job_without_jobpy_and_missing_with_file_refused() {
    let h = Harness::new(DUMMY_JOB);
    let empty = h.dir.join("empty-job");
    fs::create_dir_all(&empty).unwrap();
    let out = h.run(
        &[
            "colab",
            "run",
            "--go",
            "go to an empty job folder",
            "--max-minutes",
            "1",
            empty.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out).0);
    assert!(text(&out).0.contains("has no job.py"));
    let out = h.run_go(
        "go with a missing with file",
        "1",
        &["--with", "no-such-file.jsonl:tasks.jsonl"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out).0);
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
}

#[test]
fn with_target_may_not_leave_the_job_folder() {
    let h = Harness::new(DUMMY_JOB);
    let src = h.work.join("tasks.jsonl");
    fs::write(&src, "{}\n").unwrap();
    let out = h.run_go(
        "go with an escaping with target",
        "1",
        &["--with", &format!("{}:../evil.txt", src.display())],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out).0);
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
}

#[test]
fn previous_output_with_a_link_is_refused_before_booking() {
    let h = Harness::new(DUMMY_JOB);
    let outdir = h.dir.join("prev-out");
    fs::create_dir_all(outdir.join("out")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", outdir.join("out/bad-link")).unwrap();
    let out = h.run_go(
        "go with a linked previous output",
        "1",
        &["--out", outdir.to_str().unwrap()],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out).0);
    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());
}

#[test]
fn refused_allocation_releases_and_disarms() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go for a refused allocation", "1", &[], &[("FAKE_NEW", "refuse")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("no GPU was allocated"), "{stdout}");
    assert_eq!(h.live(), "");
    assert!(h.calls().contains("systemctl --user stop"), "{}", h.calls());
}

#[test]
fn job_error_still_releases() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go for a failing job words", "1", &[], &[("FAKE_JOB_RC", "5")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("job.py exited with 5"), "{stdout}");
    assert_eq!(h.live(), "");
    assert!(h.default_result().join("out/result.txt").is_file());
}

#[test]
fn exec_failure_still_releases() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go for a failing exec words", "1", &[], &[("FAKE_EXEC", "fail")]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out).0);
    assert_eq!(h.live(), "");
}

#[test]
fn upload_failure_still_releases() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go for a failing upload words", "1", &[], &[("FAKE_UPLOAD", "fail")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("upload failed"), "{stdout}");
    assert_eq!(h.live(), "");
}

#[test]
fn failed_release_is_loud_exit3_and_keeps_the_timer() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go("go for a failed release words", "1", &[], &[("FAKE_STOP", "fail")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(3), "{stdout}");
    assert!(stdout.contains("WARNING"), "{stdout}");
    assert!(stdout.contains("STILL BE RUNNING"), "{stdout}");
    assert!(!h.calls().contains("systemctl"), "{}", h.calls());
    assert!(!h.live().is_empty());
}

#[test]
fn orphan_from_failed_request_released_others_kept() {
    let h = Harness::new(DUMMY_JOB);
    let before = "? ep-old T4\n? ep-other L4\n";
    h.write_live(before);
    let out = h.run_go("go leaving an orphan runtime", "1", &[], &[("FAKE_NEW", "orphan")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert_eq!(h.live(), before, "{stdout}");
}

/// Far below the 600 s the fake command would sleep if it were not stopped, and far above a slow
/// disk: the journal is written through to the disk before a booking, which can take many seconds.
const STOPPED_WITHIN: Duration = Duration::from_secs(300);

#[test]
fn time_limit_during_exec_releases() {
    let h = Harness::new(DUMMY_JOB);
    let start = Instant::now();
    let out = h.run_go("go with a short exec limit", "0.05", &[], &[("FAKE_EXEC_SLEEP", "600")]);
    assert_eq!(out.status.code(), Some(124), "{}", text(&out).0);
    assert!(start.elapsed() < STOPPED_WITHIN);
    assert_eq!(h.live(), "");
}

#[test]
fn time_limit_during_request_releases() {
    let h = Harness::new(DUMMY_JOB);
    let start = Instant::now();
    let out = h.run_go(
        "go with a short request limit",
        "0.05",
        &[],
        &[("FAKE_NEW_SLEEP", "600")],
    );
    assert_eq!(out.status.code(), Some(124), "{}", text(&out).0);
    assert!(start.elapsed() < STOPPED_WITHIN);
    assert_eq!(h.live(), "");
}

#[test]
fn a_job_that_never_stops_printing_is_still_stopped() {
    let h = Harness::new(DUMMY_JOB);
    h.signalled("TERM", 15, "go for a chatty job", "1", &[("FAKE_HANG", "flood")]);
    assert_eq!(h.live(), "");
}

#[test]
fn the_gpu_is_released_when_nobody_reads_the_output() {
    let h = Harness::new(DUMMY_JOB);
    let args = [
        "colab",
        "run",
        "--go",
        "go without a reader",
        "--max-minutes",
        "1",
        h.job.to_str().unwrap(),
    ];
    let mut child = h.command(&args, &[]).stdout(Stdio::piped()).spawn().unwrap();
    drop(child.stdout.take()); // as `| head` does
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "calls: {}", h.calls());
    assert!(h.calls().contains("new -s"), "{}", h.calls());
    assert_eq!(h.live(), "");
}

#[test]
fn a_huge_unit_limit_does_not_crash_a_running_round() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go(
        "go with a huge unit limit",
        "1",
        &["--max-units", "1e300"],
        &[("FAKE_RATE", "1.00")],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out).0);
    assert_eq!(h.live(), "");
}

#[test]
fn ctrl_c_sigterm_and_sighup_release() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.signalled(
        "INT",
        2,
        "go interrupted by ctrl-c words",
        "1",
        &[("FAKE_EXEC_SLEEP", "60")],
    );
    assert_eq!(h.live(), "", "{out}");
    assert!(out.contains("interrupted by signal 2"), "{out}");

    fs::remove_file(h.state.join("calls")).unwrap();
    let out = h.signalled(
        "TERM",
        15,
        "go interrupted by sigterm words",
        "1",
        &[("FAKE_EXEC_SLEEP", "60")],
    );
    assert_eq!(h.live(), "", "{out}");

    fs::remove_file(h.state.join("calls")).unwrap();
    let out = h.signalled(
        "HUP",
        1,
        "go interrupted by sighup words",
        "1",
        &[("FAKE_EXEC_SLEEP", "60")],
    );
    assert_eq!(h.live(), "", "{out}");
}

#[test]
fn ctrl_c_during_request_releases() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.signalled(
        "INT",
        2,
        "go interrupted during the request",
        "1",
        &[("FAKE_NEW_SLEEP", "2")],
    );
    assert_eq!(h.live(), "", "{out}");
}

fn partial_case(hang: &str) {
    let h = Harness::new(PARTIAL_JOB);
    let outdir = h.dir.join("partial-out");
    let out = h.run_go(
        &format!("go cut short with {hang} output"),
        "0.1",
        &["--out", outdir.to_str().unwrap()],
        &[("FAKE_HANG", hang)],
    );
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(124), "{stdout}");
    let answers = fs::read_to_string(outdir.join("out/answers.jsonl")).unwrap();
    assert_eq!(answers.lines().count(), 3, "{answers}");
    let calls = h.calls();
    let part_at = calls
        .find("content/out/answers.jsonl")
        .unwrap_or_else(|| panic!("no partial download in {calls}"));
    let stop_at = calls.find("stop -s").expect("no stop call");
    assert!(part_at < stop_at, "partial fetch must precede release:\n{calls}");
    assert_eq!(h.live(), "", "{stdout}");
}

#[test]
fn cut_exec_fetches_partial_before_release() {
    partial_case("after");
}

#[test]
fn cut_exec_fetches_partial_when_stream_was_lost() {
    partial_case("silent");
}

#[test]
fn usage_prints_the_balance_and_changes_nothing() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run(&["colab", "usage"], &[]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("Current balance: 200.00"), "{stdout}");
    assert_eq!(h.calls(), "usage\n");
    assert!(!h.journal.exists());
    assert!(!h.work.join("results").exists());
}

#[test]
fn sessions_passes_through() {
    let h = Harness::new(DUMMY_JOB);
    h.write_live("sess1 ep-1 T4\n");
    let out = h.run(&["colab", "sessions"], &[]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("[sess1] ep-1 | Hardware: T4"), "{stdout}");
    assert_eq!(h.calls(), "sessions\n");
}

#[test]
fn login_forwards_to_usage_and_passes_the_code_through() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run(&["colab", "login"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out).0);
    assert_eq!(h.calls(), "usage\n");
    let out = h.run(&["colab", "login"], &[("FAKE_NOLOGIN", "1")]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out).0);
}

#[test]
fn logout_passes_the_code_through() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run(&["colab", "logout"], &[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(h.calls(), "logout\n");
    let out = h.run(&["colab", "logout"], &[("FAKE_LOGOUT_RC", "5")]);
    assert_eq!(out.status.code(), Some(5));
    // A tool killed by a signal reports 128+signal, never a clamped 0.
    let out = h.run(&["colab", "logout"], &[("FAKE_LOGOUT", "sigkill")]);
    assert_eq!(out.status.code(), Some(137));
}

#[test]
fn stop_verifies_the_session_is_gone() {
    let h = Harness::new(DUMMY_JOB);
    h.write_live("sess1 ep-1 T4\n");
    let out = h.run(&["colab", "stop", "sess1"], &[]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("not in the session list"), "{stdout}");
    assert_eq!(h.live(), "");
    // Stopping by endpoint works too.
    h.write_live("sess2 ep-2 L4\n");
    let out = h.run(&["colab", "stop", "ep-2"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out).0);
    assert_eq!(h.live(), "");
}

#[test]
fn stop_that_cannot_be_verified_is_exit3() {
    let h = Harness::new(DUMMY_JOB);
    h.write_live("sess1 ep-1 T4\n");
    let out = h.run(&["colab", "stop", "sess1"], &[("FAKE_STOP", "fail")]);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(3), "{stdout}");
    assert!(stdout.contains("NOT verified"), "{stdout}");
    assert_eq!(h.live(), "sess1 ep-1 T4\n");
    let out = h.run(&["colab", "stop"], &[]);
    assert_eq!(out.status.code(), Some(2));
}

fn evil_case(bytes: &[u8]) -> (Harness, Output) {
    let h = Harness::new(DUMMY_JOB);
    let evil = h.dir.join("evil.tar.gz");
    fs::write(&evil, bytes).unwrap();
    let out = h.run_go(
        "go with hostile results words",
        "1",
        &[],
        &[("FAKE_EVIL_OUT", evil.to_str().unwrap())],
    );
    (h, out)
}

#[test]
fn results_path_escaping_the_output_folder_is_refused() {
    let bytes = make_tar(&[("../escape.txt", b'0', b"bad\n", None)]);
    let (h, out) = evil_case(&bytes);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("refusing"), "{stdout}");
    assert!(!h.work.join("results/escape.txt").exists());
    assert!(!h.work.join("escape.txt").exists());
    assert_eq!(h.live(), "", "{stdout}");
}

#[test]
fn results_link_is_refused() {
    let bytes = make_tar(&[("out/link", b'2', b"", Some("/etc/passwd"))]);
    let (h, out) = evil_case(&bytes);
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("refusing"), "{stdout}");
    let result = h.default_result();
    assert!(fs::symlink_metadata(result.join("out/link")).is_err());
    assert_eq!(h.live(), "", "{stdout}");
}

#[test]
fn timer_not_armed_without_systemd_run() {
    let h = Harness::new(DUMMY_JOB);
    let path_only_fake = h.fake_bin_no_timer.to_str().unwrap().to_string();
    let out = h.run_go(
        "go without a systemd user timer",
        "1",
        &[],
        &[("PATH", &path_only_fake)],
    );
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("backup timer NOT armed"), "{stdout}");
    assert!(!h.calls().contains("systemd-run"), "{}", h.calls());
}

#[test]
fn missing_tool_books_nothing() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go(
        "go with no colab tool words",
        "1",
        &[],
        &[("CAIF_COLAB", "/nonexistent/colab-tool-xyz")],
    );
    let (stdout, _) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("cannot run"), "{stdout}");
    assert_eq!(h.calls(), "");
    // The journal was still written first (the go is spent).
    assert!(h.journal_text().contains("go with no colab tool words"));
}

#[test]
fn batch_job_resumes_with_only_the_missing_tasks() {
    let h = Harness::new(DUMMY_JOB);
    let tasks = h.work.join("tasks.jsonl");
    let mut content = String::new();
    for i in 0..12 {
        content.push_str(&format!(
            "{{\"id\": \"t{i}\", \"prompt\": \"say something\", \"max_tokens\": 5}}\n"
        ));
    }
    fs::write(&tasks, &content).unwrap();
    let outdir = h.dir.join("batch-out");
    fs::create_dir_all(outdir.join("out")).unwrap();
    fs::write(
        outdir.join("out/answers.jsonl"),
        "{\"id\": \"t0\", \"answer\": \"kept\", \"tokens_in\": 1, \"tokens_out\": 1}\n{\"id\": \"t1\", \"ans",
    )
    .unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let job_dir = manifest.join("colab/jobs/batch-inference");
    let model = job_dir.join("models/gemma-4-12b.json");
    let out = h.run(
        &[
            "colab",
            "run",
            "--go",
            "go for the batch resume words",
            "--max-minutes",
            "1",
            "--out",
            outdir.to_str().unwrap(),
            "--with",
            &format!("{}:tasks.jsonl", tasks.display()),
            "--with",
            &format!("{}:model.json", model.display()),
            job_dir.to_str().unwrap(),
        ],
        &[("CAI_ENGINE", "fake")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    let answers_text = fs::read_to_string(outdir.join("out/answers.jsonl")).unwrap();
    let good: Vec<serde_json::Value> = answers_text
        .lines()
        .filter(|l| l.ends_with('}'))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(good.len(), 12, "{answers_text}");
    assert_eq!(good[0]["answer"], "kept");
    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("out/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["answered"], 11);
    assert!(summary.get("units_estimate").is_some(), "{summary}");
    assert_eq!(h.live(), "");
}

#[test]
#[cfg(unix)]
fn symlink_or_non_dir_out_is_refused_before_booking() {
    let h = Harness::new(DUMMY_JOB);
    let secret = h.dir.join("secret");
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("secret.txt"), "private\n").unwrap();

    // Case A: --out <dir> where <dir>/out is a symlink to another directory.
    let out_a = h.dir.join("out-a");
    fs::create_dir_all(&out_a).unwrap();
    std::os::unix::fs::symlink(&secret, out_a.join("out")).unwrap();
    let res = h.run_go("go symlink prev out", "1", &["--out", out_a.to_str().unwrap()], &[]);
    assert_eq!(res.status.code(), Some(2), "{}", text(&res).0);

    // Case B: --out is a dangling symlink.
    let out_b = h.dir.join("out-dangling");
    std::os::unix::fs::symlink(h.dir.join("does-not-exist"), &out_b).unwrap();
    let res = h.run_go("go dangling out", "1", &["--out", out_b.to_str().unwrap()], &[]);
    assert_eq!(res.status.code(), Some(2), "{}", text(&res).0);

    // Case C: --out is a symlink to a real directory.
    let out_c = h.dir.join("out-link-dir");
    std::os::unix::fs::symlink(&secret, &out_c).unwrap();
    let res = h.run_go("go symlink out dir", "1", &["--out", out_c.to_str().unwrap()], &[]);
    assert_eq!(res.status.code(), Some(2), "{}", text(&res).0);

    // Case D: <dir>/out is a regular file.
    let out_d = h.dir.join("out-file-prev");
    fs::create_dir_all(&out_d).unwrap();
    fs::write(out_d.join("out"), "not a dir\n").unwrap();
    let res = h.run_go("go file prev out", "1", &["--out", out_d.to_str().unwrap()], &[]);
    assert_eq!(res.status.code(), Some(2), "{}", text(&res).0);

    assert_eq!(h.calls(), "");
    assert!(!h.journal.exists());

    // Right case: plain <dir> with plain <dir>/out/prev.txt succeeds.
    let out_ok = h.dir.join("out-ok");
    fs::create_dir_all(out_ok.join("out")).unwrap();
    fs::write(out_ok.join("out/prev.txt"), "kept\n").unwrap();
    let res = h.run_go("go plain prev out", "1", &["--out", out_ok.to_str().unwrap()], &[]);
    let (stdout, stderr) = text(&res);
    assert_eq!(res.status.code(), Some(0), "{stdout} {stderr}");
    assert_eq!(h.live(), "");
}

#[test]
fn job_output_without_trailing_newline_still_reports_exit_code() {
    let job_ok = "\
import os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
open(os.path.join(out, 'result.txt'), 'w').write('no-nl-ok\\n')
print('done', end='', flush=True)
";
    let h = Harness::new(job_ok);
    let outdir = h.dir.join("no-nl-ok");
    let out = h.run_go(
        "go no trailing newline ok",
        "1",
        &["--out", outdir.to_str().unwrap()],
        &[],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    assert_eq!(fs::read_to_string(outdir.join("out/result.txt")).unwrap(), "no-nl-ok\n");
    assert_eq!(h.live(), "");

    let job_forged = "\
print('CAI-EXIT 0', flush=True)
print('err', end='', flush=True)
raise SystemExit(1)
";
    let h = Harness::new(job_forged);
    let out = h.run_go("go forged exit marker", "1", &[], &[]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout} {stderr}");
    assert!(stdout.contains("job.py exited with 1"), "{stdout}");
    assert_eq!(h.live(), "");
}

#[test]
fn interrupted_download_still_fetches_partial_before_release() {
    let h = Harness::new(PARTIAL_JOB);
    let _out = h.signalled(
        "TERM",
        15,
        "go interrupted during download",
        "1",
        &[("FAKE_DOWNLOAD_SLEEP", "60")],
    );
    let answers = fs::read_to_string(h.dir.join("sig-out-TERM/out/answers.jsonl")).unwrap();
    assert_eq!(answers.lines().count(), 3, "{answers}");
    let calls = h.calls();
    let part_at = calls
        .find("content/out/answers.jsonl")
        .unwrap_or_else(|| panic!("no partial download in {calls}"));
    let stop_at = calls.find("stop -s").expect("no stop call");
    assert!(part_at < stop_at, "partial fetch must precede release:\n{calls}");
    assert_eq!(h.live(), "");
}

#[test]
fn cut_exec_fetches_newer_cai_write_file_without_trailing_newline() {
    let job_update = "\
import json, os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
path = os.path.join(out, 'summary.json')
first = {'answered': 1}
with open(path, 'w') as f:
    json.dump(first, f)
print('\\nCAI-WRITE summary.json ' + json.dumps(first), flush=True)
with open(path, 'w') as f:
    json.dump({'answered': 2}, f)
";
    let h = Harness::new(job_update);
    let outdir = h.dir.join("write-partial-update");
    let out = h.run_go(
        "go cut exec newer write file",
        "0.1",
        &["--out", outdir.to_str().unwrap()],
        &[("FAKE_HANG", "after")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(124), "{stdout} {stderr}");
    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("out/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["answered"], 2, "{summary}");
    assert_eq!(h.live(), "");

    let job_empty = "\
import json, os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
path = os.path.join(out, 'summary.json')
first = {'answered': 1}
with open(path, 'w') as f:
    json.dump(first, f)
print('\\nCAI-WRITE summary.json ' + json.dumps(first), flush=True)
open(path, 'w').close()
";
    let h = Harness::new(job_empty);
    let outdir = h.dir.join("write-partial-empty");
    let out = h.run_go(
        "go cut exec empty write file",
        "0.1",
        &["--out", outdir.to_str().unwrap()],
        &[("FAKE_HANG", "after")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(124), "{stdout} {stderr}");
    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("out/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["answered"], 1, "{summary}");
    assert_eq!(h.live(), "");
}

#[test]
fn unknown_post_new_rate_warns_for_max_units_and_writes_null() {
    let job = "\
import json, os
out = os.environ['CAI_OUT']
os.makedirs(out, exist_ok=True)
with open(os.path.join(out, 'summary.json'), 'w') as f:
    json.dump({'tokens_in': 100, 'tokens_out': 50}, f)
";
    for mode in ["fail", "no-rate"] {
        let h = Harness::new(job);
        let outdir = h.dir.join(format!("rate-{mode}"));
        let out = h.run_go(
            &format!("go unknown rate {mode}"),
            "1",
            &["--max-units", "1.0", "--out", outdir.to_str().unwrap()],
            &[("FAKE_POST_USAGE", mode)],
        );
        let (stdout, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(0), "{mode}: {stdout} {stderr}");
        assert!(stdout.contains("WARNING"), "{mode}: {stdout}");
        assert!(stdout.contains("--max-units"), "{mode}: {stdout}");
        let round: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(outdir.join("round.json")).unwrap()).unwrap();
        assert_eq!(round["usage_rate"], serde_json::Value::Null, "{mode}: {round}");
        let summary: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(outdir.join("out/summary.json")).unwrap()).unwrap();
        assert_eq!(summary["usage_rate"], serde_json::Value::Null, "{mode}: {summary}");
        assert_eq!(summary["units_estimate"], serde_json::Value::Null, "{mode}: {summary}");
        assert_eq!(h.live(), "");
    }

    // Right case: valid post-new rate enforces --max-units without warning.
    let h = Harness::new(job);
    let outdir = h.dir.join("rate-ok");
    let out = h.run_go(
        "go valid rate",
        "10",
        &["--max-units", "1.0", "--out", outdir.to_str().unwrap()],
        &[("FAKE_RATE", "60.00")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    assert!(stdout.contains("1 units at 60/h: limit is now 1.0 min"), "{stdout}");
    assert!(!stdout.contains("WARNING"), "{stdout}");
    let round: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("round.json")).unwrap()).unwrap();
    assert_eq!(round["usage_rate"], 60.0, "{round}");
    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("out/summary.json")).unwrap()).unwrap();
    assert_eq!(summary["usage_rate"], 60.0, "{summary}");
    assert!(summary["units_estimate"].is_number(), "{summary}");
    assert_eq!(h.live(), "");
}

#[test]
fn timeout_during_timer_arm_does_not_mark_session_requested() {
    let h = Harness::new(DUMMY_JOB);
    let outdir = h.dir.join("timer-timeout");
    let out = h.run_go(
        "go timeout during timer arm",
        "0.02",
        &["--out", outdir.to_str().unwrap()],
        &[("FAKE_TIMER_SLEEP", "2"), ("FAKE_STOP", "fail")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(124), "{stdout} {stderr}");
    let calls = h.calls();
    assert!(!calls.contains("new -s"), "{calls}");
    assert!(!calls.contains("stop -s"), "{calls}");
    assert!(calls.contains("systemctl --user stop"), "{calls}");
    let round: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outdir.join("round.json")).unwrap()).unwrap();
    assert_eq!(round["released"], true, "{round}");
}

#[test]
fn bare_relative_journal_path_works() {
    let h = Harness::new(DUMMY_JOB);
    let out = h.run_go(
        "go bare relative journal",
        "1",
        &[],
        &[("CAIF_COLAB_JOURNAL", "bookings.log")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout} {stderr}");
    let journal = h.work.join("bookings.log");
    assert!(journal.is_file(), "{}", journal.display());
    assert!(
        fs::read_to_string(&journal)
            .unwrap()
            .contains("go bare relative journal")
    );
    let second = h.run_go(
        "go bare relative journal",
        "1",
        &[],
        &[("CAIF_COLAB_JOURNAL", "bookings.log")],
    );
    assert_eq!(second.status.code(), Some(2), "{}", text(&second).1);
    assert!(text(&second).1.contains("already used"));
}

#[test]
#[cfg(unix)]
fn passthrough_handles_sigterm_promptly() {
    let h = Harness::new(DUMMY_JOB);
    let mut child = h
        .command(&["colab", "usage"], &[("FAKE_USAGE_SLEEP", "60")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn caif usage");
    let wait_start = Instant::now();
    while !h.calls().contains("usage") {
        assert!(wait_start.elapsed() < Duration::from_secs(10), "usage never started");
        if let Ok(Some(s)) = child.try_wait() {
            panic!("usage exited early: {s:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    let _ = Command::new("kill").args(["-TERM", &child.id().to_string()]).status();
    let deadline = start + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                assert!(Instant::now() < deadline, "passthrough ignored SIGTERM");
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("cannot wait: {e}"),
        }
    };
    assert_eq!(status.code(), Some(143));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
#[cfg(unix)]
fn call_abort_skips_kill_group_after_reap_and_kills_group_once_when_live() {
    let h = Harness::new(DUMMY_JOB);
    let wrap_bin = h.dir.join("wrap-bin");
    fs::create_dir_all(&wrap_bin).unwrap();
    let real_kill = on_path("kill");
    let kill_wrap = wrap_bin.join("kill");
    fs::write(
        &kill_wrap,
        format!(
            "#!/bin/sh\necho \"$*\" >> \"$FAKE_DIR/kill-calls\"\nexec {} \"$@\"\n",
            real_kill.display()
        ),
    )
    .unwrap();
    make_executable(&kill_wrap);
    let path_env = format!(
        "{}:{}:{}",
        wrap_bin.display(),
        h.fake_bin.display(),
        std::env::var("PATH").unwrap()
    );

    // Case A: child already exited and was reaped when keeper.take() aborts.
    let outdir = h.dir.join("reaped-abort");
    fs::create_dir_all(outdir.join("out/existing_dir")).unwrap();
    let out = h.run_go(
        "go reaped keeper abort",
        "1",
        &["--out", outdir.to_str().unwrap()],
        &[("PATH", &path_env), ("FAKE_EXEC", "reaped-keeper-fail")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout} {stderr}");
    assert_eq!(h.live(), "");
    let kill_calls = fs::read_to_string(h.state.join("kill-calls")).unwrap_or_default();
    assert!(kill_calls.is_empty(), "unexpected kill calls: {kill_calls}");

    // Case B: live child times out -> kill_group runs once with `-9 -<pgid>`.
    let out = h.run_go(
        "go live exec timeout kill",
        "0.03",
        &[],
        &[("PATH", &path_env), ("FAKE_EXEC_SLEEP", "60")],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(124), "{stdout} {stderr}");
    assert_eq!(h.live(), "");
    let kill_calls = fs::read_to_string(h.state.join("kill-calls")).unwrap_or_default();
    let lines: Vec<&str> = kill_calls.lines().collect();
    assert_eq!(lines.len(), 1, "expected 1 kill call, got: {kill_calls}");
    assert!(
        lines[0].starts_with("-9 -"),
        "expected process-group kill, got: {kill_calls}"
    );
}
