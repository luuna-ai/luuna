//! Apply a validated plan on this host and run one command with the terminal
//! attached. The plan decides what is reachable; nothing here widens it.
use crate::{bwrap, seatbelt, toolchain_dirs, Backend, SandboxError, SandboxPlan};
use std::path::{Path, PathBuf};

/// The command to run when none is given: the user's shell.
pub fn default_command() -> Vec<String> {
    if cfg!(windows) {
        return Vec::new(); // windows::command_line opens PowerShell.
    }
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| Path::new(s).is_file());
    vec![shell.unwrap_or_else(|| {
        if Path::new("/bin/bash").is_file() {
            "/bin/bash".into()
        } else {
            "/bin/sh".into()
        }
    })]
}

fn command_or_default(command: &[String]) -> Vec<String> {
    if command.is_empty() {
        default_command()
    } else {
        command.to_vec()
    }
}

/// Read-only toolchain directories for the Unix backends.
/// Files name resolution reads. They live under /etc, which is mounted, but a
/// host may link them elsewhere: systemd-resolved points /etc/resolv.conf into
/// /run, which is not mounted.
const RESOLVER_FILES: &[&str] = &["/etc/resolv.conf", "/etc/hosts"];

/// Every hop of each link in `files` that lies outside the `covered` mounts,
/// so the link still resolves inside the sandbox. Only those files are
/// granted, read-only, never the folders around them.
fn link_targets_outside(files: &[&str], covered: &[&str]) -> Vec<PathBuf> {
    let inside = |path: &Path| covered.iter().any(|root| path.starts_with(root));
    let mut grants = Vec::new();
    for file in files {
        let mut current = PathBuf::from(file);
        for _ in 0..8 {
            let Ok(target) = std::fs::read_link(&current) else {
                break;
            };
            let next = match current.parent() {
                Some(parent) if target.is_relative() => parent.join(&target),
                _ => target,
            };
            // Normalize "..", which a relative link usually holds.
            let mut normal = PathBuf::new();
            for part in next.components() {
                match part {
                    std::path::Component::ParentDir => {
                        normal.pop();
                    }
                    std::path::Component::CurDir => {}
                    other => normal.push(other),
                }
            }
            current = normal;
            if !inside(&current) && current.exists() && !grants.contains(&current) {
                grants.push(current.clone());
            }
        }
        if let Ok(real) = std::fs::canonicalize(file) {
            if !inside(&real) && real.is_file() && !grants.contains(&real) {
                grants.push(real);
            }
        }
    }
    grants
}

fn unix_toolchains(plan: &SandboxPlan, extra: &[PathBuf]) -> Vec<PathBuf> {
    let (covered, skipped): (&[&str], &[&str]) = match plan.backend {
        Backend::Bwrap => (bwrap::SYSTEM_RO_MOUNTS, bwrap::SKIPPED_PREFIXES),
        _ => (seatbelt::SYSTEM_READ_SUBPATHS, &[]),
    };
    let mut dirs = toolchain_dirs(plan, covered, skipped);
    if plan.backend == Backend::Bwrap {
        dirs.extend(link_targets_outside(RESOLVER_FILES, covered));
    }
    // An extra grant may be a single file, such as a CA bundle.
    dirs.extend(
        extra
            .iter()
            .filter(|d| d.is_absolute() && d.exists())
            .cloned(),
    );
    dirs
}

/// What the launcher would do, without doing it: the bwrap argument vector, the
/// Seatbelt profile, or the AppContainer command line and grants.
pub fn describe(plan: &SandboxPlan, command: &[String], extra: &[PathBuf]) -> String {
    let command = command_or_default(command);
    match plan.backend {
        Backend::Bwrap => {
            bwrap::argv(plan, "bwrap", &unix_toolchains(plan, extra), &command).join(" ")
        }
        Backend::Seatbelt => format!(
            "{} -f <profile> {}\n\n{}",
            seatbelt::SANDBOX_EXEC,
            command.join(" "),
            seatbelt::profile(plan, &unix_toolchains(plan, extra))
        ),
        Backend::AppContainer => {
            #[cfg(windows)]
            let line = crate::windows::command_line(&command, &plan.workdir);
            #[cfg(not(windows))]
            let line = command.join(" ");
            let mut text = format!(
                "AppContainer {} running {line}\nstarting in {}\nread-write: {}\nhome: {}\nnetwork: {:?}",
                plan.container_name.as_deref().unwrap_or("?"),
                plan.workdir,
                plan.repositories.iter().map(|r| r.host_path.as_str()).collect::<Vec<_>>().join(", "),
                plan.home,
                plan.network,
            );
            for dir in extra {
                text.push_str(&format!("\nread-execute: {}", dir.display()));
            }
            text
        }
        Backend::Unavailable => "no sandbox backend on this host".into(),
    }
}

/// Run `command` (or the user's shell) inside the plan's sandbox; returns the
/// exit code to propagate.
pub fn run(plan: &SandboxPlan, command: &[String], extra: &[PathBuf]) -> Result<i32, SandboxError> {
    plan.validate()?;
    std::fs::create_dir_all(&plan.home)?;
    let command = command_or_default(command);
    match plan.backend {
        Backend::Bwrap => {
            let program = crate::find_on_path("bwrap").ok_or_else(|| {
                SandboxError::Unavailable("bubblewrap (bwrap) is not installed".into())
            })?;
            let argv = bwrap::argv(
                plan,
                &program.to_string_lossy(),
                &unix_toolchains(plan, extra),
                &command,
            );
            let status = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env_clear()
                .envs(crate::sandbox_environment(plan, bwrap::SANDBOX_HOME))
                .status()?;
            Ok(exit_code(status))
        }
        Backend::Seatbelt => run_seatbelt(plan, &command, extra),
        #[cfg(windows)]
        Backend::AppContainer => crate::windows::run(plan, &command, extra),
        _ => Err(SandboxError::Unavailable(
            "no sandbox backend on this host".into(),
        )),
    }
}

fn run_seatbelt(
    plan: &SandboxPlan,
    command: &[String],
    extra: &[PathBuf],
) -> Result<i32, SandboxError> {
    // Seatbelt matches canonical paths: /var/folders is /private/var/folders.
    let mut canonical = plan.clone();
    let real = |p: &str| {
        std::fs::canonicalize(p)
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_owned())
    };
    canonical.home = real(&plan.home);
    for repository in &mut canonical.repositories {
        repository.host_path = real(&repository.host_path);
    }
    let dir = std::env::temp_dir().join(format!("luuna-sbx-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let profile = dir.join("profile.sb");
    write_private(
        &profile,
        &seatbelt::profile(&canonical, &unix_toolchains(&canonical, extra)),
    )?;
    let status = std::process::Command::new(seatbelt::SANDBOX_EXEC)
        .arg("-f")
        .arg(&profile)
        .args(command)
        .current_dir(&canonical.workdir)
        .env_clear()
        .envs(crate::sandbox_environment(plan, &canonical.home))
        .status();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(exit_code(status?))
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    options.open(path)?.write_all(text.as_bytes())
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

/// Remove the grants a Windows sandbox left; other backends keep none.
pub fn revoke(plan: &SandboxPlan, extra: &[PathBuf]) -> Result<(), SandboxError> {
    match plan.backend {
        #[cfg(windows)]
        Backend::AppContainer => crate::windows::revoke(plan, extra),
        _ => {
            let _ = extra;
            Ok(())
        }
    }
}

/// `PATH` with each folder at its real location: toolchains are granted at
/// their canonical paths, so a linked `PATH` entry would not resolve inside
/// the sandbox.
pub fn real_path_entries(path: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in std::env::split_paths(path) {
        let entry = if entry.is_absolute() {
            std::fs::canonicalize(&entry)
                .map(|real| PathBuf::from(crate::display(&real)))
                .unwrap_or(entry)
        } else {
            entry
        };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    std::env::join_paths(entries).ok()
}

fn with_real_path(mut environment: Vec<(String, String)>) -> Vec<(String, String)> {
    if let Some(path) = std::env::var_os("PATH").and_then(|path| real_path_entries(&path)) {
        environment.push(("PATH".into(), path.to_string_lossy().into_owned()));
    }
    environment
}

/// A command rewritten to run inside a plan's sandbox, for a caller that
/// starts and supervises the process itself (the runtime's agents, ADR 0072).
/// The caller still chooses the environment; `environment` lists the values
/// the sandbox needs on top of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
}

/// Wrap `command` (program first) in the plan's sandbox. `scratch` is a
/// private directory for the Seatbelt profile. Windows agents are not wrapped
/// yet: the AppContainer launcher owns its process, so this reports it as
/// unavailable and the caller warns.
pub fn wrap(
    plan: &SandboxPlan,
    command: &[String],
    extra: &[PathBuf],
    scratch: &Path,
) -> Result<Wrapped, SandboxError> {
    plan.validate()?;
    if command.is_empty() {
        return Err(SandboxError::InvalidPlan("no command to sandbox".into()));
    }
    std::fs::create_dir_all(&plan.home)?;
    match plan.backend {
        Backend::Bwrap => {
            let program = crate::find_on_path("bwrap").ok_or_else(|| {
                SandboxError::Unavailable("bubblewrap (bwrap) is not installed".into())
            })?;
            let argv = bwrap::argv(
                plan,
                &program.to_string_lossy(),
                &unix_toolchains(plan, extra),
                command,
            );
            Ok(Wrapped {
                program,
                args: argv[1..].to_vec(),
                // The host's temporary folder is not mounted; /tmp is private.
                environment: with_real_path(vec![("TMPDIR".into(), "/tmp".into())]),
            })
        }
        Backend::Seatbelt => {
            let mut canonical = plan.clone();
            let real = |p: &str| {
                std::fs::canonicalize(p)
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| p.to_owned())
            };
            canonical.home = real(&plan.home);
            for repository in &mut canonical.repositories {
                repository.host_path = real(&repository.host_path);
            }
            std::fs::create_dir_all(scratch)?;
            let profile = scratch.join("sandbox.sb");
            let _ = std::fs::remove_file(&profile);
            write_private(
                &profile,
                &seatbelt::agent_profile(&canonical, &unix_toolchains(&canonical, extra)),
            )?;
            // The shared temporary folders are not granted; temporary files
            // go to a folder inside the agent's own home.
            let temp = Path::new(&canonical.home).join("tmp");
            std::fs::create_dir_all(&temp)?;
            let mut args = vec!["-f".to_owned(), profile.to_string_lossy().into_owned()];
            args.extend(command.iter().cloned());
            Ok(Wrapped {
                program: PathBuf::from(seatbelt::SANDBOX_EXEC),
                args,
                environment: with_real_path(vec![(
                    "TMPDIR".into(),
                    temp.to_string_lossy().into_owned(),
                )]),
            })
        }
        _ => Err(SandboxError::Unavailable(
            "agents are not sandboxed on this host yet".into(),
        )),
    }
}

/// Whether this host's backend can start a process at all: user namespaces
/// can be disabled (some containers, AppArmor policies) and `sandbox-exec`
/// can be missing. The error says why, for the caller's warning.
pub fn probe(backend: Backend) -> Result<(), String> {
    let output = match backend {
        Backend::Bwrap => {
            let Some(bwrap) = crate::find_on_path("bwrap") else {
                return Err("bubblewrap (bwrap) is not installed; install it with your package manager (for example `sudo apt install bubblewrap`)".into());
            };
            std::process::Command::new(bwrap)
                .args(["--unshare-all", "--die-with-parent"])
                .args(["--ro-bind", "/", "/", "--", "true"])
                .env_clear()
                .output()
        }
        Backend::Seatbelt => std::process::Command::new(seatbelt::SANDBOX_EXEC)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .env_clear()
            .output(),
        Backend::AppContainer => {
            return Err("agents are not sandboxed on Windows yet; `lu sbx` still is".into())
        }
        Backend::Unavailable => return Err("this host has no supported sandbox backend".into()),
    };
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr);
            let line = detail.lines().next().unwrap_or("").trim();
            Err(format!(
                "the sandbox cannot start here{}",
                if line.is_empty() {
                    String::new()
                } else {
                    format!(": {}", line.chars().take(200).collect::<String>())
                }
            ))
        }
        Err(error) => Err(format!("the sandbox cannot start here: {error}")),
    }
}

#[cfg(all(test, unix))]
mod resolver_tests {
    use super::link_targets_outside;
    use std::path::PathBuf;

    #[test]
    fn a_resolver_link_out_of_the_mounts_grants_only_its_targets() {
        let root = std::env::temp_dir().join(format!("luuna-resolv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A bwrap host's mounts are real folders, but the temporary folder can be
        // reached through a link (/var -> /private/var on macOS): build the
        // fixture at its real path, as the PATH test below does.
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let etc = root.join("etc");
        let run = root.join("run/systemd/resolve");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("stub-resolv.conf"), "nameserver 127.0.0.53\n").unwrap();
        std::fs::write(etc.join("hosts"), "127.0.0.1 localhost\n").unwrap();
        std::os::unix::fs::symlink(
            "../run/systemd/resolve/stub-resolv.conf",
            etc.join("resolv.conf"),
        )
        .unwrap();
        let resolv = etc.join("resolv.conf").to_string_lossy().into_owned();
        let hosts = etc.join("hosts").to_string_lossy().into_owned();
        let covered = etc.to_string_lossy().into_owned();
        let grants = link_targets_outside(&[resolv.as_str(), hosts.as_str()], &[covered.as_str()]);
        let expected: PathBuf = root.join("run/systemd/resolve/stub-resolv.conf");
        assert!(grants
            .iter()
            .any(|g| std::fs::canonicalize(g).unwrap() == expected));
        assert!(
            grants.iter().all(|g| g.is_file()),
            "only files are granted: {grants:?}"
        );
        assert!(
            !grants.iter().any(|g| g.ends_with("hosts")),
            "a file under the mounts needs no grant"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, unix))]
mod path_tests {
    #[test]
    fn linked_path_entries_are_given_at_their_real_location() {
        let root = std::env::temp_dir().join(format!("luuna-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("toolchain/bin")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::os::unix::fs::symlink(root.join("toolchain"), root.join("tools")).unwrap();
        let path = std::env::join_paths([root.join("tools/bin"), "/usr/bin".into()]).unwrap();
        let real = super::real_path_entries(&path).unwrap();
        let entries: Vec<_> = std::env::split_paths(&real).collect();
        assert_eq!(entries[0], root.join("toolchain/bin"));
        assert_eq!(entries.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
