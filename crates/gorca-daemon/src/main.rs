// SPDX-License-Identifier: GPL-3.0-or-later
//! `gorca` binary entry point. See the library crate for what is wired.

use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::Result;
use gorca_daemon::{Parsed, RunExit, USAGE};
use gorca_rt::CancellationToken;

/// Clear the user unit's start-limit counter before restarting it. The counter counts exit-75
/// forced restarts too (ADR-0013 section 3), so leaving safe mode on the third start without
/// this ends in `start-limit-hit` and starts `gorca-fallback.service`.
fn reset_start_limit() -> bool {
    Command::new("systemctl")
        .args(["--user", "reset-failed", "gorca.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Restart the user unit after `gorca safe-mode off` when it is active. Returns whether the
/// request succeeded and the message to print. Only called from the CLI path; private-session
/// runs (explicit state dir or `STATE_DIRECTORY`) never touch systemd.
fn restart_unit() -> (bool, String) {
    let active = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "gorca.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !active {
        return (true, "restart gorca\n".to_owned());
    }
    if !reset_start_limit() {
        return (
            false,
            "gorca: systemctl --user reset-failed gorca.service failed\n".to_owned(),
        );
    }
    let restarted = Command::new("systemctl")
        .args(["--user", "restart", "gorca.service"])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if restarted {
        (true, "restarting gorca.service\n".to_owned())
    } else {
        (
            false,
            "gorca: systemctl --user restart gorca.service failed\n".to_owned(),
        )
    }
}

fn main() -> Result<ExitCode> {
    // First statement (ADR-0027 CD-1): detect the CPU and resolve the kernel table before any
    // argument or config parsing can run a kernel. The disable list comes from `--cpu-disable`
    // (a minimal argv scan that runs no kernel) or `GORCA_CPU_DISABLE`. Nothing is logged yet.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cpu_list =
        gorca_daemon::cpu_disable_arg(&argv).or_else(|| std::env::var("GORCA_CPU_DISABLE").ok());
    let cpu = gorca_cpu::init(cpu_list.as_deref());
    // `gorca --version [--verbose]`: the revision the binary was built from (a test harness
    // compares it with the tree it measures); verbose adds the CPU feature report.
    if argv.first().map(String::as_str) == Some("--version") {
        println!("gorca {}", env!("GORCA_GIT_REV"));
        if argv.iter().any(|a| a == "--verbose" || a == "-v") {
            print!("{}", gorca_cpu::active().describe());
        }
        return Ok(ExitCode::SUCCESS);
    }
    // `gorca --identity-helper`: the tiny identity service of gorca-identity.service, which runs
    // outside the daemon's sandbox (ADR-0026 section 2.7). Nothing else of the daemon starts.
    if std::env::args().nth(1).as_deref() == Some("--identity-helper") {
        let notify_socket = std::env::var_os("NOTIFY_SOCKET");
        return match gorca_connector_atspi::run_identity_helper(
            |k| std::env::var(k).ok(),
            notify_socket.as_deref(),
        ) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e) => {
                eprintln!("gorca identity helper: {e}");
                Ok(ExitCode::FAILURE)
            }
        };
    }
    // Where the identity helper listens (read here, the only place that reads the environment).
    gorca_connector_atspi::configure_identity(gorca_connector_atspi::IdentityConfig::from_env(
        |k| std::env::var(k).ok(),
    ));
    // Opt-in: segment text in the `debug.explain_last` log (default off, it can be private).
    if std::env::var_os("GORCA_EXPLAIN_TEXT").is_some_and(|v| v == "1") {
        gorca_core::set_explain_text(true);
    }
    let opts = match gorca_daemon::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(opts)) => opts
            .with_env(|k| std::env::var(k).ok())
            .with_default_ext_dir(&gorca_daemon::default_ext_dirs(), |k| std::env::var(k).ok()),
        Ok(Parsed::Config(cmd)) => {
            let default = gorca_daemon::Options::default()
                .with_env(|k| std::env::var(k).ok())
                .config_path;
            let (text, ok) = gorca_daemon::run_config_cmd(&cmd, default.as_deref());
            print!("{text}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Input(cmd)) => {
            let default = gorca_daemon::Options::default()
                .with_env(|k| std::env::var(k).ok())
                .config_path;
            let (text, ok) = gorca_daemon::run_input_cmd(&cmd, default.as_deref());
            print!("{text}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Ctl(cmd)) => {
            let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
            let (code, out, err) = gorca_daemon::run_ctl(cmd, address.as_deref());
            print!("{out}");
            eprint!("{err}");
            return Ok(if code == 0 {
                ExitCode::SUCCESS
            } else {
                match code {
                    1 => ExitCode::from(1),
                    2 => ExitCode::from(2),
                    _ => ExitCode::from(3),
                }
            });
        }
        Ok(Parsed::Settings(page)) => {
            let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
            let bin = std::env::var_os("GORCA_SETTINGS_BIN")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from);
            let (code, out, err) =
                gorca_daemon::run_settings(page.as_deref(), address.as_deref(), bin.as_deref());
            print!("{out}");
            eprint!("{err}");
            return Ok(if code == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(u8::try_from(code).unwrap_or(3))
            });
        }
        Ok(Parsed::Dict(cmd)) => {
            let default = gorca_daemon::Options::default()
                .with_env(|k| std::env::var(k).ok())
                .config_path;
            let out = gorca_daemon::run_dict_cmd(&cmd, default.as_deref());
            print!("{}", out.stdout);
            eprint!("{}", out.stderr);
            return Ok(if out.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Debug(cmd)) => {
            let mut o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            if let Some(sd) = &cmd.state_dir {
                o.layout = gorca_daemon::StateLayout::resolve(Some(sd), &|k| std::env::var(k).ok());
            }
            match gorca_daemon::graph_export::execute(&cmd, o.layout.state_dir.as_deref()) {
                Ok(()) => {}
                Err(e) => {
                    eprintln!("gorca debug: {e}");
                    return Ok(ExitCode::FAILURE);
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Parsed::FieldExport(cmd)) => {
            let mut o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            if let Some(sd) = &cmd.state_dir {
                o.layout = gorca_daemon::StateLayout::resolve(Some(sd), &|k| std::env::var(k).ok());
            }
            match gorca_daemon::field_export::execute(&cmd, o.layout.state_dir.as_deref()) {
                Ok(()) => {}
                Err(e) => {
                    eprintln!("gorca debug: {e}");
                    return Ok(ExitCode::FAILURE);
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Parsed::ContentExport(cmd)) => {
            let mut o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            if let Some(sd) = &cmd.state_dir {
                o.layout = gorca_daemon::StateLayout::resolve(Some(sd), &|k| std::env::var(k).ok());
            }
            match gorca_daemon::content_export::execute(&cmd, o.layout.state_dir.as_deref()) {
                Ok(()) => {}
                Err(e) => {
                    eprintln!("gorca debug: {e}");
                    return Ok(ExitCode::FAILURE);
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Parsed::Weights(cmd)) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let (text, ok) = gorca_daemon::run_weights_cmd(&cmd, o.weights_pack.as_deref());
            print!("{text}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::WebBridge(cmd)) => {
            let (out, err, ok) = gorca_daemon::run_webbridge_cmd(&cmd, &|k| std::env::var(k).ok());
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Takeover(cmd)) => {
            let env = gorca_daemon::TakeoverEnv::from_env(|k| std::env::var(k).ok());
            let (out, err, ok) = gorca_daemon::run_takeover_cmd(cmd, &env);
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::ImportOrca(cmd)) => {
            let paths = gorca_daemon::ImportPaths::from_env(|k| std::env::var(k).ok());
            let (out, err, ok) =
                gorca_daemon::run_import_cmd(cmd, &paths, &|k| std::env::var(k).ok());
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Tutorial) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let paths = gorca_daemon::OnboardingPaths::from_options(&o);
            let lang = gorca_i18n::Lang::from_code(&o.env_language);
            let (out, err, ok) = gorca_daemon::run_onboarding_cli(
                gorca_daemon::OnboardingCliAction::Start,
                paths.as_ref(),
                lang,
            );
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Onboarding(action)) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let paths = gorca_daemon::OnboardingPaths::from_options(&o);
            let lang = gorca_i18n::Lang::from_code(&o.env_language);
            let (out, err, ok) = gorca_daemon::run_onboarding_cli(action, paths.as_ref(), lang);
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Guide(topic)) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let lang = gorca_i18n::Lang::from_code(&o.env_language);
            let doc_dir = std::env::var_os("GORCA_DOC_DIR")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from);
            let (out, err, ok) =
                gorca_daemon::run_help_cmd(topic.as_deref(), lang, doc_dir.as_deref());
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Doctor) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let (out, err, ok) = gorca_daemon::run_doctor_cmd(&o);
            print!("{out}");
            eprint!("{err}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Diag(cli)) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let (text, ok) = gorca_daemon::run_diag_cli(&cli, &o.layout, o.home.as_deref(), &|k| {
                std::env::var(k).ok()
            });
            print!("{text}");
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::SafeMode(cmd)) => {
            let o = gorca_daemon::Options::default().with_env(|k| std::env::var(k).ok());
            let out = gorca_daemon::safe_mode_cmd(cmd, &o.layout);
            print!("{}", out.text);
            let mut ok = out.ok;
            if out.restart {
                // A private session or explicit state dir never touches the user's systemd unit.
                let private =
                    o.state_dir.is_some() || std::env::var_os("STATE_DIRECTORY").is_some();
                if private {
                    println!("restart gorca");
                } else {
                    let (restarted, msg) = restart_unit();
                    print!("{msg}");
                    ok = ok && restarted;
                }
            }
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::PluginPins) => {
            print!("{}", gorca_daemon::plugins::first_party_pins_text());
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Parsed::Plugin(cmd)) => {
            let Some(env) = gorca_plugin_host::admin::Env::from_env(|k| std::env::var(k).ok())
            else {
                eprintln!("gorca: neither XDG_DATA_HOME/XDG_CONFIG_HOME nor HOME is set");
                return Ok(ExitCode::FAILURE);
            };
            let stdin = std::io::stdin();
            let mut out = std::io::stdout();
            let ok = gorca_plugin_host::admin::run(&cmd, &env, &mut stdin.lock(), &mut out);
            return Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Ok(Parsed::Help) => {
            print!("{USAGE}");
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) => {
            eprintln!("gorca: {e}\n\n{USAGE}");
            return Ok(ExitCode::from(2));
        }
    };
    gorca_daemon::init_tracing()?;
    if let Err(e) = cpu {
        // Cannot happen when init is first; kept visible rather than silent.
        tracing::info!(target: "gorca::cpu", "cpu: {e}");
    }
    gorca_cpu::log_report();
    // Test-only fault injection knobs (M11), set once before the daemon starts its lanes.
    if let Some((lane, ms)) = &opts.test_stall {
        gorca_rt::set_test_stall(lane, *ms);
    }
    if let Some(lane) = &opts.test_panic {
        gorca_rt::set_test_panic(lane);
    }
    // Capture-only panic hook: installed for the daemon run only (never for --version, --help,
    // identity-helper, config, plugin, diag or safe-mode).
    gorca_daemon::install_panic_hook();
    // The environment is read here only: `GORCA_RTKIT_BUS_ADDRESS` points the rtkit client at a
    // bus (the harness replaces DBUS_SYSTEM_BUS_ADDRESS with nothing), else the system bus.
    let rtkit_bus = ["GORCA_RTKIT_BUS_ADDRESS", "DBUS_SYSTEM_BUS_ADDRESS"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()));
    let mut opts = opts;
    opts.topology = opts.topology.resolve(rtkit_bus.as_deref());
    let runtime = gorca_daemon::build_runtime_for(
        opts.topology,
        opts.topology_report.as_deref(),
        rtkit_bus.as_deref(),
    )?;
    let state_dir = opts.layout.state_dir.clone();
    // Outer catch_unwind: a panic escaping the main future maps to a crash report and exit 70.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.block_on(gorca_daemon::run(opts, CancellationToken::new()))
    }));
    gorca_daemon::finish_topology();
    // Do not wait forever for a stuck blocking task: the process must exit.
    runtime.shutdown_timeout(Duration::from_secs(2));
    let code = match result {
        Ok(Ok(RunExit::Clean)) => ExitCode::SUCCESS,
        Ok(Ok(RunExit::Restart)) => ExitCode::from(75),
        Ok(Ok(RunExit::Crash)) => ExitCode::from(70),
        Ok(Err(e)) => {
            eprintln!("gorca: {e:#}");
            ExitCode::FAILURE
        }
        Err(_) => {
            let _ = gorca_daemon::report_main_panic(state_dir.as_deref());
            eprintln!("gorca: fatal panic; crash report written if a state directory is known");
            ExitCode::from(70)
        }
    };
    Ok(code)
}
