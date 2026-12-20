use super::*;
use std::os::unix::fs::PermissionsExt;

const WAIT: Duration = Duration::from_secs(5);
const RUN: Mode<'_> = Mode::Run {
    modules: false,
    trace_links: false,
};
const KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const SETUP: &str = r#"#!/bin/bash
set -eu
[[ $1 == --self-host && $2 =~ ^[0-9a-f]{32}$ ]]
[[ $PWD == "$HOME" && $HOME == "$CFFIXED_USER_HOME" && $TMPDIR == "$HOME/tmp" && -d $TMPDIR ]]
[[ $GIT_CONFIG_GLOBAL == /dev/null && $GIT_CONFIG_NOSYSTEM == 1 && $GIT_TERMINAL_PROMPT == 0 ]]
[[ $PATH == /usr/bin:/bin:/usr/sbin:/sbin && $LC_ALL == C ]]
[[ -z ${BRUK_HOME:-}${NSH_APP_DIR:-}${CODEX_HOME:-}${GIT_DIR:-}${CARGO_MANIFEST_DIR:-} ]]
token=$2
pid=$$
channel=dev
secrets=memory
modules='"fixture.offline","bruk.keychain"'
sessions="$HOME/Library/Application Support/Bruk Dev/Sessions"
profile="$sessions/11111111-2222-4333-8444-555555555555"
mkdir -p "$profile"
db="$profile/bruk.db"
touch "$db"
send() {
    printf '{"event":"%s","channel":"%s","token":"%s","pid":%s,"profile":"%s","db":"%s","modules":[%s],"secrets":"%s"}\n' \
      "$1" "$channel" "$token" "$pid" "$profile" "$db" "$modules" "$secrets"
}
ready() {
    send ready
    IFS= read -r line
    [[ $line == "$token${1-}" ]]
}
"#;

struct Fixture {
    _temp: TempDir,
    image: PathBuf,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let image = temp.path().join("private Bruk Dev");
        fs::write(&image, format!("{SETUP}\n{body}\n")).unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o700)).unwrap();
        Self { _temp: temp, image }
    }

    fn run(&self, mode: Mode<'_>) -> Result<Run> {
        launch(&self.image, mode, WAIT, &|| false)
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.image.with_extension(suffix)
    }
}

#[test]
fn ready_ack_completion_exit_and_private_home_are_required() {
    let f = Fixture::new("ready; send complete");
    let first = f.run(RUN).unwrap();
    let second = f.run(RUN).unwrap();
    assert_ne!(first.profile, second.profile);
    assert_eq!(
        first._temp.path().metadata().unwrap().permissions().mode() & 0o077,
        0
    );
    assert!(first.profile.join("bruk.db").is_file());
    let old = first.profile.clone();
    drop(first);
    assert!(!old.exists());
    assert!(second.profile.exists());
}

#[test]
fn wrong_identity_missing_messages_and_shutdown_failures_are_rejected() {
    for body in [
        "exit 0",
        "echo invalid",
        "echo '[]'",
        "printf '%09000d\\n' 0",
        "send complete",
        r#"printf '%s\n%s\n' "$(send ready)" "$(send complete)""#,
        "token=foreign; send ready",
        "channel=release; send ready",
        "pid=1; send ready",
        "ready; exit 0",
        "ready; send ready",
        "ready; echo bad",
        "ready; token=wrong; send complete",
        "ready; send complete; send complete",
        "ready; send complete; echo garbage",
        "ready; send complete; exit 19",
    ] {
        assert!(Fixture::new(body).run(RUN).is_err(), "accepted {body}");
    }
}

#[test]
fn the_profile_database_and_services_must_match_at_both_events() {
    for body in [
        r#"modules='"fixture.offline"'; send ready"#,
        "secrets=keychain; send ready",
        "profile=/tmp; send ready",
        "db=$HOME/other; send ready",
        r#"rm "$db"; ln -s /dev/null "$db"; send ready"#,
        r#"mv "$profile" "$HOME/moved"; ln -s "$HOME/moved" "$profile"; send ready"#,
        "ready; secrets=external; send complete",
        r#"ready; send complete; rm "$db""#,
        r#"ready; profile="$sessions/22222222-2222-4333-8444-555555555555"
           mkdir "$profile"; db="$profile/bruk.db"; touch "$db"; send complete"#,
    ] {
        assert_eq!(
            Fixture::new(body).run(RUN).err(),
            Some(LaunchError::Profile),
            "{body}"
        );
    }
}

fn archive(key: &str) -> Mode<'_> {
    Mode::Archive {
        case: "both",
        peer: 1,
        http: 2,
        service: 3,
        barrier: 4,
        logs: 5,
        key,
    }
}

#[test]
fn credentials_only_cross_stdin_after_matching_ready_and_never_enter_diagnostics() {
    let body = r#"
[[ $# == 3 && $3 == --archive ]]
key=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
[[ $(/bin/ps -p $$ -o command=) != *"$key"* && $(/usr/bin/env) != *"$key"* ]]
modules='"fixture.offline","fixture.receiver","bruk.langfuse","bruk.keychain"'
ready " both 1 2 3 4 5 $key"
"#;
    Fixture::new(&format!("{body}\nsend complete"))
        .run(archive(KEY))
        .unwrap();
    let f = Fixture::new(&format!(
        "{body}\necho \"$key $HOME $token\" >&2\necho \"$key $HOME $token\""
    ));
    let error = f.run(archive(KEY)).err().unwrap();
    assert_eq!(error, LaunchError::Complete);
    assert_eq!(error.to_string(), "missing or invalid completion event");
    assert_eq!(format!("{error:?}"), "Complete");
    let f = Fixture::new(r#"send ready; if read -r line; then touch "$0.leak"; fi"#);
    assert_eq!(f.run(archive(KEY)).err(), Some(LaunchError::Profile));
    assert!(!f.file("leak").exists());
    assert_eq!(
        f.run(archive("malformed\nkey")).err(),
        Some(LaunchError::Options)
    );
}

#[test]
fn telemetry_and_event_settings_use_the_private_acknowledgement() {
    for (mode, flag, options, modules) in [
        (
            Mode::Telemetry {
                case: "stop-relay",
                collector: 11,
                peer: 12,
            },
            "--telemetry",
            "stop-relay 11 12",
            "",
        ),
        (
            Mode::Telemetry {
                case: "viewer",
                collector: 11,
                peer: 12,
            },
            "--telemetry-viewer",
            "viewer 11 12",
            r#""bruk.langfuse","#,
        ),
        (
            Mode::WorkflowEvents {
                case: "small",
                collector: 42,
            },
            "--workflow-events",
            "small 42",
            r#""fixture.receiver","#,
        ),
        (
            Mode::WorkflowEvents {
                case: "document",
                collector: 42,
            },
            "--document-events",
            "document 42",
            r#""fixture.receiver","#,
        ),
    ] {
        let body = format!(
            r#"
[[ $# == 3 && $3 == {flag} ]]
modules='"fixture.offline",{modules}"bruk.keychain"'
ready " {options}"
send complete
"#
        );
        Fixture::new(&body).run(mode).unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn offline_sandbox_blocks_even_loopback_connections() {
    let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = server.local_addr().unwrap().port();
    let connect = format!("/usr/bin/nc -z 127.0.0.1 {port}");
    Fixture::new(&format!("{connect}; ready; send complete"))
        .run(RUN)
        .unwrap();
    for (mode, flag) in [
        (Mode::Artifacts, "--artifacts"),
        (Mode::Feature, "--feature"),
    ] {
        let body = format!(
            r#"[[ $3 == {flag} ]]
if {connect}; then exit 91; fi
ready
send complete"#
        );
        Fixture::new(&body).run(mode).unwrap();
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "wait for the OS to reap a fixture helper"
)]
fn assert_gone(pid: i32) {
    let deadline = Instant::now() + WAIT;
    // SAFETY: signal zero only checks the process's existence.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "left helper running");
        std::thread::sleep(TICK);
    }
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn the_deadline_includes_waiting_for_ready_and_waiting_for_exit() {
    for prefix in ["", "ready; send complete"] {
        let f = Fixture::new(&format!("{prefix}\nread -r line"));
        let result = launch(&f.image, RUN, Duration::from_millis(500), &|| false);
        assert_eq!(result.err(), Some(LaunchError::Timeout), "{prefix}");
    }
}

#[test]
fn timeout_or_cancellation_closes_stdin_then_stops_only_the_owned_group() {
    let other = ChildCommand::new("/bin/sleep")
        .arg("30")
        .timeout(Duration::from_secs(30))
        .spawn_piped()
        .unwrap();
    for cancel in [false, true] {
        let f = Fixture::new(
            r#"
ready
trap '' TERM
sleep 30 &
echo "$$ $!" > "$0.pids"
if ! read -r line; then touch "$0.eof"; fi
wait
"#,
        );
        let timeout = if cancel { WAIT } else { Duration::from_secs(1) };
        let result = launch(&f.image, RUN, timeout, &|| {
            cancel && f.file("pids").exists()
        });
        assert_eq!(
            result.err(),
            Some(if cancel {
                LaunchError::Cancelled
            } else {
                LaunchError::Timeout
            })
        );
        assert!(f.file("eof").exists());
        assert!(other.try_wait().unwrap().is_none());
        for pid in fs::read_to_string(f.file("pids"))
            .unwrap()
            .split_whitespace()
        {
            assert_gone(pid.parse().unwrap());
        }
    }
    other.terminate();
    other.wait_timeout(WAIT).unwrap().unwrap();
}

#[test]
fn interrupted_module_log_reads_keep_the_reason_for_stopping() {
    let profile = tempfile::tempdir().unwrap();
    let folder = profile.path().join("modules");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("parity.log"), "start 42").unwrap();
    let opened = std::cell::Cell::new(false);
    let exchange = Exchange {
        home: profile.path(),
        token: "",
        services: vec![],
        deadline: Instant::now() + WAIT,
        // Let inspection open the file, then cancel on its first read.
        cancelled: &|| opened.replace(true),
    };
    assert_eq!(
        exchange.check_modules(profile.path()),
        Err(LaunchError::Cancelled)
    );
    let expired = Exchange {
        deadline: Instant::now() - Duration::from_secs(1),
        cancelled: &|| false,
        ..exchange
    };
    assert_eq!(
        expired.check_modules(profile.path()),
        Err(LaunchError::Timeout)
    );
}

#[test]
fn module_registration_and_helper_exit_are_checked_even_after_success() {
    let mode = Mode::Run {
        modules: true,
        trace_links: true,
    };
    let setup = r#"
[[ $3 == --trace-links ]]
modules='"fixture.offline","bruk.langfuse","bruk.keychain"'
ready " modules"
mkdir "$profile/modules"
cd "$profile/modules"
sleep 30 &
helper=$!
echo "$helper" > "$0.pid"
echo "start $$" > parity.log
echo "helper $helper 6" > lifecycle.log
"#;
    let f = Fixture::new(&format!("{setup}\nsend complete"));
    f.run(mode).unwrap();
    assert_gone(
        fs::read_to_string(f.file("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    );
    for tamper in [
        "echo 'start 1234' >> parity.log",
        "echo 'helper -1' > lifecycle.log",
        "rm lifecycle.log",
    ] {
        let f = Fixture::new(&format!("{setup}\n{tamper}\nsend complete"));
        assert_eq!(f.run(mode).err(), Some(LaunchError::Modules), "{tamper}");
    }
    let f = Fixture::new(&format!(
        "{setup}\necho 'helper {}' > lifecycle.log\nsend complete",
        std::process::id()
    ));
    assert_eq!(f.run(mode).err(), Some(LaunchError::Descendants));
}

#[test]
fn verification_errors_hide_the_snapshot_path() {
    let temp = tempfile::tempdir().unwrap();
    let copy = Snapshot {
        checkout: temp.path().to_owned(),
        bundle: temp.path().join("private path"),
        digest: "private".into(),
    };
    let error = copy.launch(RUN, WAIT).err().unwrap();
    assert_eq!(error.to_string(), "Dev snapshot verification failed");
    assert_eq!(format!("{error:?}"), "Verification");
}
