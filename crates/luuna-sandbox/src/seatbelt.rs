//! macOS: the Seatbelt (SBPL) profile for a plan, run with `sandbox-exec -f`.
//! It starts from `(deny default)` and grants system reads, toolchain reads,
//! the repositories and the sandbox home. Seatbelt matches canonical paths
//! (`/var` is `/private/var`), so the launcher canonicalizes before rendering.
use crate::{Network, SandboxPlan};
use std::path::PathBuf;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

pub const SYSTEM_READ_SUBPATHS: &[&str] = &[
    "/usr",
    "/System",
    "/Library",
    "/bin",
    "/sbin",
    "/opt",
    "/private/etc",
    "/private/var/db",
    "/private/var/select",
    "/dev",
];

/// The rules an open network adds: IP traffic in and out, sockets to make
/// it, and the system resolver's socket. No other Unix-domain socket.
pub const NETWORK_OPEN: &[&str] = &[
    "(allow system-socket)",
    "(allow network-outbound (remote ip \"*:*\"))",
    "(allow network-inbound (local ip \"*:*\"))",
    "(allow network-bind (local ip \"*:*\"))",
    "(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))",
];

/// The `lu sbx` profile: an interactive shell also gets the shared
/// temporary folders, as other macOS tools expect.
pub fn profile(plan: &SandboxPlan, toolchains: &[PathBuf]) -> String {
    render(plan, toolchains, true)
}

/// An agent's profile (ADR 0072): no shared temporary folder, whose other
/// files belong to other programs and sessions; the agent's `TMPDIR` is a
/// folder inside its own home.
pub fn agent_profile(plan: &SandboxPlan, toolchains: &[PathBuf]) -> String {
    render(plan, toolchains, false)
}

fn render(plan: &SandboxPlan, toolchains: &[PathBuf], shared_temp: bool) -> String {
    let mut lines = vec![
        ";; Luuna project sandbox (ADR 0036)".to_owned(),
        "(version 1)".into(),
        "(deny default)".into(),
        "(allow process-fork)".into(),
        "(allow process-exec)".into(),
        "(allow signal (target same-sandbox))".into(),
        "(allow sysctl-read)".into(),
        "(allow mach-lookup)".into(),
        "(allow ipc-posix-shm)".into(),
        "(allow iokit-open)".into(),
        // Path resolution (stat, getcwd) must work across the filesystem even
        // where reading contents is denied, or shells cannot resolve their cwd.
        "(allow file-read-metadata)".into(),
        "(allow file-read* (literal \"/\"))".into(),
    ];
    for path in SYSTEM_READ_SUBPATHS {
        lines.push(format!("(allow file-read* (subpath {}))", quoted(path)));
    }
    for path in toolchains {
        lines.push(format!(
            "(allow file-read* (subpath {}))",
            quoted(&path.to_string_lossy())
        ));
    }
    let writable = "(allow file-read* file-write* (subpath {}))";
    for path in plan
        .repositories
        .iter()
        .map(|r| r.host_path.as_str())
        .chain([plan.home.as_str()])
        .chain(
            shared_temp
                .then_some(["/private/tmp", "/private/var/folders"])
                .into_iter()
                .flatten(),
        )
    {
        lines.push(writable.replace("{}", &quoted(path)));
    }
    lines.push("(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\"))".into());
    lines.push("(allow file-ioctl (literal \"/dev/tty\"))".into());
    if plan.network == Network::Open {
        // IP only (ADR 0072: nothing else on the host is reachable). A bare
        // `(allow network*)` also lets a process connect to Unix-domain
        // sockets, such as Docker's, whose daemon runs outside the sandbox.
        // The one Unix socket granted is mDNSResponder's, for name lookups.
        lines.extend(NETWORK_OPEN.iter().map(|rule| (*rule).to_owned()));
    }
    format!("{}\n", lines.join("\n"))
}

/// An SBPL string literal.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Backend, SandboxRepository, PLAN_VERSION};

    #[test]
    fn denies_by_default_and_grants_only_the_plan() {
        let plan = SandboxPlan {
            version: PLAN_VERSION,
            project_id: "p".into(),
            backend: Backend::Seatbelt,
            available: true,
            reason: None,
            workdir: "/Users/dev/github".into(),
            host_root: None,
            home: "/Users/dev/Library/Luuna/sandboxes/p/home".into(),
            repositories: vec![SandboxRepository {
                repository_id: "app".into(),
                host_path: "/Users/dev/github/app \"x\"".into(),
                sandbox_path: "/Users/dev/github/app \"x\"".into(),
            }],
            network: Network::None,
            container_name: None,
            notes: vec![],
        };
        let text = profile(&plan, &[PathBuf::from("/Users/dev/.cargo/bin")]);
        assert!(text.contains("(deny default)"));
        assert!(text
            .contains(r#"(allow file-read* file-write* (subpath "/Users/dev/github/app \"x\""))"#));
        assert!(text.contains(r#"(allow file-read* (subpath "/Users/dev/.cargo/bin"))"#));
        assert!(!text.contains("(allow network"));
        assert!(!text.contains(r#"(subpath "/Users/dev")"#));
        assert!(text.contains("/private/var/folders"));
        let agent = agent_profile(&plan, &[]);
        assert!(
            !agent.contains("/private/tmp") && !agent.contains("/private/var/folders"),
            "{agent}"
        );
        assert!(agent.contains(r#"(allow file-read* file-write* (subpath "/Users/dev/Library/Luuna/sandboxes/p/home"))"#));
    }

    fn open_plan(repository: &str) -> SandboxPlan {
        SandboxPlan {
            version: PLAN_VERSION,
            project_id: "p".into(),
            backend: Backend::Seatbelt,
            available: true,
            reason: None,
            workdir: repository.into(),
            host_root: None,
            home: format!("{repository}/.sandbox-home"),
            repositories: vec![SandboxRepository {
                repository_id: "app".into(),
                host_path: repository.into(),
                sandbox_path: repository.into(),
            }],
            network: Network::Open,
            container_name: None,
            notes: vec![],
        }
    }

    #[test]
    fn an_open_network_allows_ip_and_no_unix_sockets() {
        let text = agent_profile(&open_plan("/Users/dev/github/app"), &[]);
        for rule in NETWORK_OPEN {
            assert!(text.contains(rule), "{rule} in {text}");
        }
        assert!(!text.contains("(allow network*)"), "{text}");
        // Every network rule names IP traffic or the resolver's socket.
        for line in text.lines().filter(|line| line.contains("network")) {
            assert!(
                line.contains("(remote ip ")
                    || line.contains("(local ip ")
                    || line.contains("mDNSResponder"),
                "an unbounded network rule: {line}"
            );
        }
    }

    /// The real check (macOS only): with the network open, a sandboxed
    /// process cannot connect to a Unix socket the host listens on, even one
    /// inside the repository it may write, while the same connect outside
    /// the sandbox works.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_open_network_cannot_reach_a_unix_socket() {
        use std::io::Write;
        use std::os::unix::net::UnixListener;
        use std::process::Command;
        let directory = tempfile::tempdir().expect("a temporary folder");
        let repository = directory.path().canonicalize().expect("canonical folder");
        std::fs::create_dir(repository.join(".sandbox-home")).unwrap();
        let socket = repository.join("s");
        let listener = UnixListener::bind(&socket).expect("listen on a Unix socket");
        let accepting = std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.write_all(b"reached\n");
            }
        });
        let profile_path = repository.join("profile.sb");
        let plan = open_plan(&repository.to_string_lossy());
        std::fs::write(&profile_path, agent_profile(&plan, &[])).unwrap();
        let connect = |sandboxed: bool| {
            let mut command = if sandboxed {
                let mut command = Command::new(SANDBOX_EXEC);
                command.arg("-f").arg(&profile_path).arg("/usr/bin/nc");
                command
            } else {
                Command::new("/usr/bin/nc")
            };
            command
                .args(["-U", "-w", "2"])
                .arg(&socket)
                .stdin(std::process::Stdio::null())
                .output()
                .expect("run nc")
        };
        let outside = connect(false);
        assert!(
            String::from_utf8_lossy(&outside.stdout).contains("reached"),
            "the socket answers outside the sandbox: {outside:?}"
        );
        let inside = connect(true);
        assert!(
            !String::from_utf8_lossy(&inside.stdout).contains("reached"),
            "the sandbox reached a Unix socket: {inside:?}"
        );
        drop(accepting);
    }
}
