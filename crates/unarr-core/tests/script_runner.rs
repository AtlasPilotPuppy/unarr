//! The runner of the *Custom Script* connections
//! (`notifications::script`), with real scripts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use unarr_core::notifications::script::{missing_interpreter, run, Variables, FULL_IMAGE};

#[path = "common/callsites.rs"]
mod callsites;

const LONG: Duration = Duration::from_secs(60);

/// A folder of the test's own, removed with it.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("unarr-script-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }

    /// An executable file. Another process writes it: were it open for
    /// writing here while another test starts a script, that child would
    /// hold it for an instant, and starting it would be "Text file busy".
    fn script(&self, name: &str, text: &str) -> String {
        let (from, to) = (self.path(&format!("{name}.text")), self.path(name));
        std::fs::write(&from, text).unwrap();
        let copied = std::process::Command::new("cp")
            .args([&from, &to])
            .status()
            .unwrap();
        assert!(copied.success());
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        to
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Run a script and give what was logged too.
async fn logged(path: &str) -> (Result<i32, String>, String) {
    let lines = Lines::default();
    let writer = lines.clone();
    callsites::never_cache_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let result = run(path, &Variables::default(), LONG).await;
    let text = String::from_utf8_lossy(&lines.0.lock().unwrap()).into_owned();
    (result, text)
}

fn gone(pid: &str) -> bool {
    // A zombie nobody waited for yet is gone too.
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_or(true, |s| s.rsplit(')').next().unwrap().trim().starts_with('Z'))
}

#[tokio::test]
async fn the_exit_code_is_reported() {
    let folder = Folder::new("exit");
    let none = Variables::default();
    let path = folder.script("ok.sh", "#!/bin/sh\nexit 0\n");
    assert_eq!(run(&path, &none, LONG).await, Ok(0));
    let path = folder.script("three.sh", "#!/bin/sh\nexit 3\n");
    assert_eq!(run(&path, &none, LONG).await, Ok(3));
    // Ended by a signal: 128 and its number.
    let path = folder.script("killed.sh", "#!/bin/sh\nkill -TERM $$\n");
    assert_eq!(run(&path, &none, LONG).await, Ok(143));
}

/// The variables as they are, next to the daemon's environment and in its
/// folder; no argument; no shell reads a value.
#[tokio::test]
async fn the_script_gets_the_variables_and_the_environment() {
    let folder = Folder::new("env");
    let out = folder.path("out");
    let path = folder.script(
        "a script; true.sh",
        &format!(
            "#!/bin/sh\n{{ echo \"$#\"; pwd; echo \"$PATH\"; echo \"$sonarr_series_title\"; \
             echo \"[$sonarr_empty]\"; echo \"${{sonarr_empty+set}}\"; echo \"$sonarr_cut\"; }} > '{out}'\n"
        ),
    );
    let mut variables = Variables::default();
    let title = "$(touch /tmp/x) `id` \"quoted\" ; rm -rf / & | 進撃の巨人 é";
    variables
        .set("Sonarr_Series_Title", title)
        .set("Sonarr_Empty", "")
        .set("Sonarr_Cut", "before\0after");
    assert_eq!(run(&path, &variables, LONG).await, Ok(0));
    let text = std::fs::read_to_string(&out).unwrap();
    let here = std::env::current_dir().unwrap();
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        [
            "0",
            here.to_str().unwrap(),
            &std::env::var("PATH").unwrap(),
            title,
            "[]",
            "set",
            "before",
        ]
    );
}

#[tokio::test]
async fn the_output_is_logged_line_by_line() {
    let folder = Folder::new("output");
    let path = folder.script(
        "talk.sh",
        "#!/bin/sh\nprintf 'one\\r\\n\\n  \\ntwo\\rthree'\necho wrong >&2\nprintf 'not \\377 text\\n' >&2\nexit 4\n",
    );
    let (result, log) = logged(&path).await;
    assert_eq!(result, Ok(4));
    for line in ["talk.sh: one", "talk.sh: two", "talk.sh: three"] {
        assert!(
            log.lines().any(|l| l.contains("DEBUG") && l.ends_with(line)),
            "{line}: {log}"
        );
    }
    for line in ["talk.sh: wrong", "talk.sh: not \u{fffd} text"] {
        assert!(
            log.lines().any(|l| l.contains("ERROR") && l.ends_with(line)),
            "{line}: {log}"
        );
    }
    assert!(!log.contains("talk.sh:  \n"), "blank lines are left out: {log}");
    assert!(
        log.contains(&format!("Executed external script: {path} - Status: 4")),
        "{log}"
    );
    assert!(log.contains("Script Output: "), "{log}");
}

/// Endless lines, and one line without end: read to the end, for the
/// script not to stop on a full pipe, and logged up to a point.
#[tokio::test]
async fn an_output_without_end_is_cut() {
    let folder = Folder::new("flood");
    let path = folder.script(
        "flood.sh",
        "#!/bin/sh\nyes 'a line of the flood' | head -c 20000000\nhead -c 20000000 /dev/zero | tr '\\0' x\n",
    );
    let (result, log) = logged(&path).await;
    assert_eq!(result, Ok(0));
    assert!(log.len() < 2 * 1024 * 1024, "{} bytes logged", log.len());
    assert_eq!(log.matches("prints too much").count(), 1);
}

#[tokio::test]
async fn a_script_that_does_not_end_is_stopped_with_what_it_started() {
    let folder = Folder::new("limit");
    let pids = folder.path("pids");
    let path = folder.script(
        "forever.sh",
        &format!("#!/bin/sh\nsleep 600 &\necho $$ $! > '{pids}'\nwait\n"),
    );
    let result = run(&path, &Variables::default(), Duration::from_secs(2)).await;
    assert_eq!(
        result,
        Err(format!(
            "The script '{path}' did not end within 2 seconds and was stopped"
        ))
    );
    let pids = std::fs::read_to_string(&pids).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    for pid in pids.split_whitespace() {
        while !gone(pid) {
            assert!(Instant::now() < until, "{pid} still runs");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// A program left in the background keeps the output open: the script is
/// over all the same, and the program is left alone.
#[tokio::test]
async fn what_a_script_leaves_in_the_background_is_not_waited_for() {
    let folder = Folder::new("background");
    let pid = folder.path("pid");
    let path = folder.script("leave.sh", &format!("#!/bin/sh\nsleep 60 &\necho $! > '{pid}'\n"));
    let start = Instant::now();
    assert_eq!(run(&path, &Variables::default(), LONG).await, Ok(0));
    assert!(start.elapsed() < Duration::from_secs(30));
    let pid = std::fs::read_to_string(&pid).unwrap();
    assert!(!gone(pid.trim()));
    let _ = std::process::Command::new("kill").arg(pid.trim()).status();
}

#[tokio::test]
async fn a_script_that_reads_its_input_finds_it_empty() {
    let folder = Folder::new("stdin");
    let path = folder.script("read.sh", "#!/bin/sh\ncat\nexit 5\n");
    assert_eq!(run(&path, &Variables::default(), LONG).await, Ok(5));
}

/// .NET's words for a start that fails; there is no shell to fall back on.
#[tokio::test]
async fn what_cannot_start_says_why() {
    let folder = Folder::new("start");
    let none = Variables::default();
    let here = std::env::current_dir().unwrap();
    let failed = |path: &str, why: &str| {
        Err(format!(
            "An error occurred trying to start process '{path}' with working directory '{}'. {why}",
            here.display()
        ))
    };
    let path = folder.script("plain.sh", "#!/bin/sh\n");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(run(&path, &none, LONG).await, failed(&path, "Permission denied"));
    let path = folder.script("nobang.sh", "echo no first line\n");
    assert_eq!(run(&path, &none, LONG).await, failed(&path, "Exec format error"));
    let path = folder.path("absent.sh");
    assert_eq!(
        run(&path, &none, LONG).await,
        failed(&path, "No such file or directory")
    );
    // Not a program of the `PATH`.
    assert_eq!(run("sh", &none, LONG).await, Err("Invalid Path: 'sh'".into()));
    assert_eq!(run("", &none, LONG).await, Err("Invalid Path: ''".into()));
    // A NUL byte in the path is an error, not a panic.
    assert!(run("/tmp/a\0b", &none, LONG).await.is_err());
}

/// The system says "No such file" of the script when it is its interpreter
/// that is missing, as in an image without a shell.
#[tokio::test]
async fn a_missing_interpreter_is_named_with_the_image_that_has_it() {
    let folder = Folder::new("interpreter");
    let path = folder.script("bash.sh", "#! /nowhere/bash -e\necho\n");
    let error = run(&path, &Variables::default(), LONG).await.unwrap_err();
    assert_eq!(
        error,
        format!(
            "The script '{path}' cannot start: it needs '/nowhere/bash', which is not there. {FULL_IMAGE}"
        )
    );
    assert!(error.contains("-full"));
    assert_eq!(missing_interpreter(&path).as_deref(), Some("/nowhere/bash"));

    let path = folder.script("windows.sh", "#!/bin/sh\r\necho\r\n");
    let error = run(&path, &Variables::default(), LONG).await.unwrap_err();
    assert!(error.contains("Windows line ending"), "{error}");
    // Another matter than the image's.
    assert_eq!(missing_interpreter(&path), None);

    let path = folder.script("here.sh", "#!/bin/sh\n");
    assert_eq!(missing_interpreter(&path), None);
    assert_eq!(missing_interpreter(&folder.path("absent.sh")), None);
    assert!(Path::new("/bin/sh").exists());
}
