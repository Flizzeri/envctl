//! The client binary, end to end. Off Linux it refuses. On Linux, as root,
//! it runs against a real runner on a thread. The client's socket path is a
//! constant, so the runner is started at the real path, `/run/envctl`; the
//! test skips if that folder exists already.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Stdio};

fn envctl_run(args: &[&str], cwd: &std::path::Path) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_envctl-run"))
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(not(target_os = "linux"))]
#[test]
fn off_linux_it_refuses_with_126() {
    let (code, out, err) = envctl_run(&["true"], &std::env::temp_dir());
    assert_eq!(code, Some(126));
    assert_eq!(out, "");
    assert!(err.starts_with("envctl-run: refused: "), "{err}");
    assert!(err.contains("only on Linux"), "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn against_a_runner() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::time::Duration;

    use envctl_workspace::runner::{Config, DirectSignaller, Ids, RUN_DIR, Runner};

    if !rustix::process::getuid().is_root() {
        eprintln!("skipping: not root");
        return;
    }
    if std::path::Path::new(RUN_DIR).exists() {
        eprintln!("skipping: {RUN_DIR} exists");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let chmod = |path: &std::path::Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    chmod(dir.path(), 0o755);
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    chmod(&work, 0o755);
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    chmod(&locked, 0o700);

    // 1. No runner: nothing runs, and it says why.
    let (code, out, err) = envctl_run(&["echo hi"], &work);
    assert_eq!(code, Some(126), "{err}");
    assert_eq!(out, "");
    assert!(
        err.starts_with("envctl-run: refused: cannot reach the runner ("),
        "{err}"
    );

    // 2. A runner at the real path.
    let mut config = Config::production(
        1002,
        Default::default(),
        env!("CARGO_BIN_EXE_envctl-runner").into(),
    );
    config.peer_uid = 0;
    config.agent = Ids {
        uid: 1000,
        gid: 1000,
    };
    config.hook = Ids {
        uid: 1003,
        gid: 1003,
    };
    config.kill_grace = Duration::from_secs(1);
    config.signaller = Arc::new(DirectSignaller);
    let runner = Runner::start(config).unwrap_or_else(|e| panic!("{e}"));
    std::thread::spawn(move || runner.run());

    let result = std::panic::catch_unwind(|| {
        let (code, out, err) = envctl_run(&["echo hi; exit 3"], &work);
        assert_eq!((code, out.as_str()), (Some(3), "hi\n"), "{err}");

        let (code, out, err) = envctl_run(&["false"], &work);
        assert_eq!((code, out.as_str(), err.as_str()), (Some(1), "", ""));

        let (code, out, err) = envctl_run(&["echo", "a b"], &work);
        assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "a b\n", ""));

        // 3. A folder the user cannot enter: nothing runs, exit 126, and the
        // line the helper printed is the client's stderr.
        let (code, out, err) = envctl_run(&["echo should-not-run"], &locked);
        assert_eq!((code, out.as_str()), (Some(126), ""), "{err}");
        assert!(
            err.starts_with("envctl-run: refused: cannot enter "),
            "{err}"
        );

        // 3b. A refusal from the runner itself: a request it will not run.
        let (code, _, err) = envctl_run(&[], &work);
        assert_eq!(code, Some(126), "{err}");
        assert!(
            err.starts_with("envctl-run: refused: the runner said no ("),
            "{err}"
        );
    });
    let _ = std::fs::remove_dir_all(RUN_DIR);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
