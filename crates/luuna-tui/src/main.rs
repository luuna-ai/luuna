//! `luuna-tui` (installed as `lu` and `luuna`): the Luuna terminal client. With a command it runs
//! one cataloged action (crate::cli); without one on a terminal, or for `init`, it opens the
//! interactive workbench, whose actions run in process (crate::bridge).
use luuna_tui::{
    cli::{self, Next, Process},
    protocol::safe_text,
};
use std::io::{self, IsTerminal};

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let executable = std::env::args().next().unwrap_or_default();
    let basename = std::path::Path::new(&executable)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    // `--component-verb <group> <verb> …` (hidden) answers whether the words are a component
    // verb or a local word such as `prime`, so the Windows launcher can run those without
    // starting the runtime (ADR 0078, 0086).
    if argv.first().map(String::as_str) == Some("--component-verb") {
        let local = argv
            .get(1)
            .is_some_and(|word| luuna_tui::map::local(word).is_some());
        return if local || luuna_tui::map::component_call(&argv[1..]).is_some() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::from(1)
        };
    }
    // `lu <group> <verb>` for a component verb (ADR 0076) runs before private runtime settings
    // are loaded: it works on the current folder's store, needs no runtime, and the agent hooks
    // that call it must never inherit saved credentials.
    if let Some((component, args, group, verb)) = luuna_tui::map::component_call(&argv) {
        let before = argv.iter().position(|t| t == "--").unwrap_or(argv.len());
        if argv[2..before.max(2)]
            .iter()
            .any(|t| t == "--help" || t == "-h")
        {
            let program = std::env::var("LUUNA_CLI_NAME")
                .ok()
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| luuna_tui::help::DEFAULT_NAME.into());
            print!(
                "{}",
                luuna_tui::components::verb_page(
                    &program,
                    group,
                    verb,
                    &luuna_tui::components::help_subcommand(&argv[2..before.max(2)]),
                )
                .await
            );
            return std::process::ExitCode::SUCCESS;
        }
        return exit_code(luuna_tui::components::dispatch(component, &args).await);
    }
    // `lu prime` (ADR 0086) is the agent hooks' session start: like a component verb it runs
    // before private settings, the runtime or stdin are touched. Through a removed program name
    // (`luuna-atlas prime` from an old hook) it still only says what replaced that name.
    let help_prime = argv.len() == 2 && argv[0] == "help" && argv[1] == "prime";
    if (argv.first().map(String::as_str) == Some("prime") || help_prime)
        && luuna_tui::components::removed_name(basename).is_none()
    {
        let program = std::env::var("LUUNA_CLI_NAME")
            .ok()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| luuna_tui::help::DEFAULT_NAME.into());
        let args = if help_prime {
            vec!["--help".to_string()]
        } else {
            argv[1..].to_vec()
        };
        let report = luuna_tui::agent_context::main(&args, &program).await;
        print!("{}", report.stdout);
        eprint!("{}", report.stderr);
        return exit_code(report.code);
    }
    // `lu watch` and `lu jev` (ADR 0099) run in the client on the current folder's store, like
    // `prime`: no runtime, no saved credentials in the watched app's environment.
    if matches!(argv.first().map(String::as_str), Some("watch" | "jev"))
        && luuna_tui::components::removed_name(basename).is_none()
    {
        let program = std::env::var("LUUNA_CLI_NAME")
            .ok()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| luuna_tui::help::DEFAULT_NAME.into());
        let report = if argv[0] == "watch" {
            luuna_tui::watch::watch(&argv[1..], &program).await
        } else {
            luuna_tui::watch::jev_main(&argv[1..], &program).await
        };
        print!("{}", report.stdout);
        eprint!("{}", report.stderr);
        return exit_code(report.code);
    }
    // The component names (`luuna-missions`, `lbc`, `lu missions`, the short aliases) were
    // removed (ADR 0078): say what replaced them instead of reporting an unknown command.
    let removed = luuna_tui::components::removed_name(basename)
        .map(|group| (basename.to_string(), group))
        .or_else(|| {
            argv.first().and_then(|word| {
                luuna_tui::components::removed_name(word).map(|group| (word.clone(), group))
            })
        });
    if let Some((old, group)) = removed {
        eprintln!(
            "`{old}` was removed: its commands are now `lu {group} <verb>`. Run `lu {group} --help` for them."
        );
        if luuna_tui::components::hook_program(&old) {
            eprintln!(
                "An agent hook calling it is out of date: run `lu {group} setup claude` again to replace it."
            );
            return std::process::ExitCode::from(1);
        }
        return std::process::ExitCode::from(2);
    }
    // The workbench's settings file (keys, colors): print every default, or where it is read.
    match argv.first().map(String::as_str) {
        Some("--print-config") => {
            print!("{}", luuna_tui::config::defaults_json());
            return std::process::ExitCode::SUCCESS;
        }
        Some("--config-path") => {
            match luuna_tui::config::path() {
                Some(path) => println!("{}", path.display()),
                None => println!("(no home directory; set LUUNA_TUI_CONFIG)"),
            }
            return std::process::ExitCode::SUCCESS;
        }
        _ => {}
    }
    // The desktop app's local start (ADR 0065): one JSON line on stdout, errors on stderr.
    if argv.first().map(String::as_str) == Some("desktop-connection") && argv.len() == 1 {
        return match luuna_tui::setup::desktop_connection().await {
            Ok(line) => {
                println!("{line}");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Luuna desktop connection: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    // Credentials (ADR 0070): before the relaunch, so nothing saved is in the
    // environment yet and `status` shows the real source of each value.
    if argv.first().map(String::as_str) == Some("auth") {
        return match luuna_tui::setup::auth(&argv[1..]) {
            Ok(text) => {
                print!("{text}");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Luuna credentials: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if argv.first().map(String::as_str) == Some("config") {
        let result = (|| {
            let path = luuna_tui::config::path()
                .ok_or_else(|| io::Error::other("Set HOME or LUUNA_TUI_CONFIG"))?;
            if argv.len() == 1 {
                println!("Settings: {}\nChange a setting: lu config set <name> <JSON value>\nExample: lu config set keyboard_enhancement false", path.display());
                return Ok(());
            }
            if argv.len() != 4 || argv[1] != "set" {
                return Err(io::Error::other("Usage: lu config set <name> <JSON value>"));
            }
            let value = serde_json::from_str(&argv[3]).map_err(io::Error::other)?;
            luuna_tui::config::set(&path, &argv[2], value)?;
            println!(
                "Settings saved to {}. They load when the workbench opens.",
                path.display()
            );
            Ok::<_, io::Error>(())
        })();
        return match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Luuna settings: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    // Load saved private settings by relaunching, without changing environment
    // variables from a multi-threaded async process. Explicit overrides win.
    if std::env::var_os("LUUNA_PRIVATE_SETTINGS_LOADED").is_none() {
        let init = argv.first().map(String::as_str) == Some("init") && !offline(&argv);
        // `init --yes` (ADR 0085) runs the private setup without a terminal; its answers are
        // checked first, so a usage error installs and saves nothing.
        let unattended = if init {
            luuna_tui::prime::unattended_answers(&argv[1..])
        } else {
            None
        };
        if let Some(Err(message)) = &unattended {
            let program = std::env::var("LUUNA_CLI_NAME")
                .ok()
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| luuna_tui::help::DEFAULT_NAME.into());
            eprintln!("{program} init: {message}");
            return std::process::ExitCode::from(2);
        }
        let unattended = unattended.is_some();
        let init =
            init && (unattended || (io::stdin().is_terminal() && io::stdout().is_terminal()));
        let prepared = async {
            let mut vars = match luuna_tui::setup::directory() {
                Ok(directory) => luuna_tui::setup::load(&directory.join("environment.json"))?,
                Err(error) if init => return Err(error),
                Err(_) => std::collections::BTreeMap::new(),
            };
            if init {
                // One identity (ADR 0089): what this shell supplies is saved
                // first, so adopting the running runtime's never restarts it.
                for note in luuna_tui::setup::adopt_identity(&mut vars).await? {
                    eprintln!("{note}");
                }
                let before = vars.clone();
                luuna_tui::setup::prepare_with(
                    &luuna_tui::components::install_root(),
                    &mut vars,
                    !unattended,
                )
                .await?;
                // A runtime started on an earlier launch keeps the settings
                // it started with; restart it when init changed them.
                if vars != before {
                    luuna_tui::setup::restart_owned_runtime(&vars).await?;
                }
                luuna_tui::setup::ensure_runtime(&vars).await?;
            } else if offline(&argv) {
                // Help and version never mint a token or start the runtime.
            } else {
                // No token to type (ADR 0069): mint one for the default local
                // runtime when none is set or saved. A failure here leaves the
                // hidden prompt as the fallback.
                if let Err(error) = luuna_tui::setup::ensure_service_token(&mut vars).await {
                    eprintln!("Luuna setup: {error}");
                }
                // Starts the saved local runtime when it is not already
                // running, so the workbench and commands are ready on launch.
                let default_url = std::env::var("LUUNA_URL")
                    .ok()
                    .or_else(|| vars.get("LUUNA_URL").cloned())
                    .is_none_or(|url| url.trim().is_empty() || url == luuna_tui::cli::DEFAULT_URL);
                if default_url && vars.contains_key("LUUNA_API_TOKEN") {
                    match luuna_tui::setup::start_runtime(&vars).await {
                        Err(error) => eprintln!("Luuna runtime: {error}"),
                        // After a rebuild the old runtime still answers:
                        // commands keep working against it, and stderr says
                        // so (luuna-bd04). The workbench and `shutdown` skip it.
                        Ok(client)
                            if !matches!(
                                argv.first().map(String::as_str),
                                None | Some("shutdown")
                            ) =>
                        {
                            let program = std::env::var("LUUNA_CLI_NAME")
                                .ok()
                                .map(|n| n.trim().to_string())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| luuna_tui::help::DEFAULT_NAME.into());
                            if let Ok(installed) = luuna_tui::setup::installed_runtime() {
                                if let Some(note) = luuna_tui::setup::stale_build_note(
                                    &client, &installed, &program,
                                )
                                .await
                                {
                                    eprintln!("{note}");
                                }
                            }
                        }
                        Ok(_) => {}
                    }
                }
                // Which Pi, and whether the runtime that answers is the one the
                // saved settings name (ADR 0089): only this block has them.
                if argv.first().map(String::as_str) == Some("doctor") {
                    for note in luuna_tui::setup::doctor_notes(&vars).await {
                        eprintln!("{note}");
                    }
                }
            }
            // `lu restart` records the restart and the runtime stops
            // (luuna-fe51); Luuna then starts it again once the old process
            // has stopped, also when its settings come only from this shell.
            let restart =
                !init && !offline(&argv) && argv.first().map(String::as_str) == Some("restart");
            if init || restart || !vars.is_empty() {
                // Before the stop: the folder the running runtime uses.
                let saved = if restart {
                    Some((
                        vars.clone(),
                        luuna_tui::setup::running_data_dir(&vars).await,
                    ))
                } else {
                    None
                };
                let mut command = tokio::process::Command::new(std::env::current_exe()?);
                command
                    .args(&argv)
                    .env("LUUNA_PRIVATE_SETTINGS_LOADED", "1");
                for (name, value) in luuna_tui::setup::relaunch_environment(vars) {
                    command.env(name, value);
                }
                let status = command.status().await?;
                if let Some((vars, data_dir)) = saved.filter(|_| status.success()) {
                    luuna_tui::setup::complete_restart(&vars, data_dir.as_deref()).await?;
                }
                return Ok(Some(status));
            }
            Ok::<_, io::Error>(None)
        }
        .await;
        match prepared {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(1);
                return exit_code(code);
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("Luuna setup: {error}");
                return std::process::ExitCode::FAILURE;
            }
        }
    }
    // `--guide init [--guide-flag key=value]...` opens the guide directly (the tests' entry).
    let next = if argv.first().map(String::as_str) == Some("--guide") {
        match guide_arguments(&argv) {
            Ok(flags) => Next::Workbench { guide: Some(flags) },
            Err(message) => {
                eprintln!("Luuna terminal: {message}");
                return std::process::ExitCode::from(2);
            }
        }
    } else {
        let mut process = Process::real();
        cli::main(argv, &mut process).await
    };
    match next {
        Next::Exit(code) => exit_code(code),
        Next::Workbench { guide } => match luuna_tui::workbench::run(guide).await {
            Ok(code) => std::process::ExitCode::from(code),
            Err(error) => {
                eprintln!("Luuna terminal: {}", safe_text(&error.to_string()));
                std::process::ExitCode::FAILURE
            }
        },
    }
}

fn guide_arguments(argv: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut args = argv.iter().skip(1);
    if args.next().map(String::as_str) != Some("init") {
        return Err("The only guide is init.".into());
    }
    let mut flags = Vec::new();
    while let Some(arg) = args.next() {
        if arg != "--guide-flag" {
            return Err(format!("Unknown terminal option {arg}."));
        }
        let spec = args.next().ok_or("--guide-flag needs key=value")?;
        match spec.split_once('=') {
            Some((key @ ("path" | "project"), value)) if !value.is_empty() => {
                flags.push((key.to_string(), value.to_string()))
            }
            _ => return Err("--guide-flag takes path=<dir> or project=<id>".into()),
        }
    }
    Ok(flags)
}

/// Arguments that only print help or the catalogue, which never mint a token
/// or start the runtime (ADR 0069).
fn offline(argv: &[String]) -> bool {
    match argv.first().map(String::as_str) {
        None => !(io::stdin().is_terminal() && io::stdout().is_terminal()),
        Some("help" | "--help" | "-h" | "catalog" | "--version" | "-V") => true,
        // A bare group word prints its page (ADR 0076), as does a bare `agent` (ADR 0102).
        Some(word) if argv.len() == 1 && luuna_tui::map::group(word).is_some() => true,
        // Every `lu agent` command works on the private data folder alone (ADR 0102).
        Some("agent") => true,
        Some(_) => argv
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--help" || arg == "-h"),
    }
}

/// The process exit code; codes beyond a byte (a sandboxed command's, on Windows) leave unchanged,
/// as Node's did.
fn exit_code(code: i32) -> std::process::ExitCode {
    match u8::try_from(code) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(_) => std::process::exit(code),
    }
}
