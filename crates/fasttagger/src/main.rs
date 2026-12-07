//! The `fasttagger` binary: the window, `--selftest`, or what is asked without a window.

// A release build on Windows is a GUI program: no console window opens behind it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;
use fasttagger::agent::{self, Agent};
use fasttagger::app::{App, AppConfig, native_file_picker, native_folder_picker};
use fasttagger::cli::{self, Asked};
use fasttagger::ends::Running;
use fasttagger::theme;
#[cfg(feature = "ui-test")]
use fasttagger::ui_test;
use fasttagger::worker::WorkerConfig;
use fasttagger_core::store::{self, StagedBy};
use fasttagger_core::{Result, engine, import, portable};
use std::cell::Cell;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// How large the window is at first.
const SIZE: egui::Vec2 = egui::vec2(1380.0, 900.0);

fn say(line: &str) {
    // A closed pipe at the other end is not this program's failure.
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn complain(line: &str) {
    let _ = writeln!(std::io::stderr(), "fasttagger: {line}");
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mistaken = |message: &str, usage: &str| {
        complain(&format!("{message}\n\n{usage}"));
        ExitCode::from(2)
    };
    match cli::asked(&args) {
        Some(Ok(asked)) => return without_a_window(asked),
        Some(Err(message)) => return mistaken(&message, "fasttagger COMMAND --help says what a command takes."),
        None => {}
    }
    let args = match cli::parse(args) {
        Ok(args) => args,
        Err(message) => return mistaken(&message, cli::USAGE),
    };
    if args.help {
        say(cli::USAGE);
        say(&format!("\n{}", cli::commands()));
        #[cfg(feature = "ui-test")]
        say(&format!("\n{}", cli::UI_TEST_USAGE));
        return ExitCode::SUCCESS;
    }
    if args.version {
        say(&format!("fasttagger {}", env!("CARGO_PKG_VERSION")));
        return ExitCode::SUCCESS;
    }
    // Only a `ui-test` build has the window's MCP server, and only it is bound to disposable photos.
    #[cfg(feature = "ui-test")]
    let allowed = {
        let (port, host) = (std::env::var_os(ui_test::PORT), std::env::var_os(ui_test::HOST));
        match ui_test::guard(&args, port.as_deref(), host.as_deref()) {
            Ok(allowed) => allowed,
            Err(message) => {
                complain(&message);
                return ExitCode::from(2);
            }
        }
    };
    #[cfg(feature = "ui-test")]
    let watch = match ui_test::slow_answers(std::env::var_os(ui_test::SLOW_ANSWERS).as_deref()) {
        Ok(watch) => watch,
        Err(message) => {
            complain(&message);
            return ExitCode::from(2);
        }
    };
    #[cfg(not(feature = "ui-test"))]
    let watch = None;
    let data_dir = match data_dir(args.data_dir.clone()) {
        Ok(dir) => dir,
        Err(e) => {
            complain(&e.message);
            return ExitCode::FAILURE;
        }
    };
    if args.selftest {
        return selftest(&args, &data_dir);
    }

    // A port that is taken is said before there is a window.
    #[cfg(feature = "ui-test")]
    let listener = match allowed.port.map(fasttagger::mcp_http::bind).transpose() {
        Ok(listener) => listener,
        Err(e) => {
            complain(&format!("the MCP server cannot have its port: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let (running, told) = Running::begin(&data_dir);
    running.watch_panics();
    for line in told {
        complain(&line);
    }
    // On disposable photos, the user's own FastPhotoTagger is left alone.
    #[cfg(feature = "ui-test")]
    let fpt_folder = if allowed.photo_root.is_none() {
        import::fpt_folder()
    } else {
        None
    };
    #[cfg(not(feature = "ui-test"))]
    let fpt_folder = import::fpt_folder();
    // A test build keeps to its own folder with the trash too; the product uses the user's.
    #[cfg(feature = "ui-test")]
    let home_trash = allowed.photo_root.as_ref().map(|root| root.join("Trash"));
    #[cfg(not(feature = "ui-test"))]
    let home_trash = None;
    // Portable use: the settings file next to the program. A test build on disposable photos has one only
    // inside their folder.
    let settings_file = std::env::current_exe()
        .ok()
        .and_then(|program| portable::file_beside(&program));
    #[cfg(feature = "ui-test")]
    let settings_file = settings_file.filter(|file| {
        allowed
            .photo_root
            .as_ref()
            .is_none_or(|root| fasttagger::agent::is_inside(root, file))
    });
    let config = AppConfig {
        worker: WorkerConfig {
            data_dir,
            fpt_folder,
            home_trash,
            settings_file,
        },
        pick_folder: native_folder_picker(),
        pick_file: native_file_picker(),
        initial_folder: args.folder,
        #[cfg(feature = "ui-test")]
        photo_root: allowed.photo_root,
        watch,
    };
    #[cfg(feature = "ui-test")]
    if args.headless {
        return headless(config, listener, running);
    }
    let opened = Cell::new(false);
    let mut config = Some(config);
    #[cfg(feature = "ui-test")]
    let mut listener = listener;
    // Why each renderer before the one that is tried could not draw the window.
    let mut unusable: Vec<String> = Vec::new();
    let mut window = Ok(());
    for &(renderer, name) in RENDERERS {
        let drawn_with = match unusable.as_slice() {
            [] => format!("The window is drawn with {name}."),
            before => format!("The window is drawn with {name}, because {}.", before.join("; ")),
        };
        window = eframe::run_native(
            "FastTagger",
            options(renderer),
            Box::new(|created| {
                opened.set(true);
                let config = config.take().ok_or("the window was started twice")?;
                if RENDERERS.len() > 1 {
                    complain(&drawn_with);
                }
                let mut app = App::new(config, &created.egui_ctx)?;
                app.drawn_with(drawn_with);
                // On macOS the menus are in the menu bar (SPEC.md §12.2). A test build keeps the window's
                // own, which its tests use as on every system.
                #[cfg(not(feature = "ui-test"))]
                app.install_menu_bar();
                #[cfg(feature = "ui-test")]
                if let Some(listener) = listener.take() {
                    attach(&created.egui_ctx, listener)?;
                }
                Ok(Box::new(app))
            }),
        );
        // Only a renderer that could not draw the window at all makes way for the next: nothing was
        // started with it.
        match &window {
            Err(e) if !opened.get() => {
                let e = e.to_string();
                unusable.push(format!(
                    "{name} could not be used: {}",
                    e.trim_end().trim_end_matches('.')
                ));
            }
            _ => break,
        }
    }
    match window {
        Ok(()) => {
            running.closed();
            ExitCode::SUCCESS
        }
        Err(e) => {
            let what = match (&e, opened.get()) {
                (eframe::Error::AppCreation(_), _) => format!("The window could not be started: {e}"),
                (_, true) => format!("The window ended with an error: {e}"),
                (_, false) if unusable.len() > 1 => format!("The window could not be opened. {}.", unusable.join("; ")),
                (_, false) => format!("The window could not be opened: {e}"),
            };
            running.ended(&what);
            let message = match (&e, opened.get()) {
                (eframe::Error::AppCreation(_), _) => what,
                (_, true) => format!(
                    "{what}\n\nPending changes are kept. What a write left unfinished is settled at the next start."
                ),
                (_, false) => format!("{what}\n\n{NEEDS} No photo was changed."),
            };
            complain(&message);
            // Without a console nobody reads that line.
            if cfg!(windows) {
                rfd::MessageDialog::new()
                    .set_title("FastTagger")
                    .set_level(rfd::MessageLevel::Error)
                    .set_description(message)
                    .show();
            }
            ExitCode::FAILURE
        }
    }
}

/// What draws the window, the first that can, with the name that is said of it. Only Windows has a
/// second one: DirectX 12, which Windows draws in software where it has no driver for a
/// graphics card.
#[cfg(not(windows))]
const RENDERERS: &[(eframe::Renderer, &str)] = &[(eframe::Renderer::Glow, "OpenGL (glow)")];
#[cfg(windows)]
const RENDERERS: &[(eframe::Renderer, &str)] = &[
    (eframe::Renderer::Glow, "OpenGL (glow)"),
    (eframe::Renderer::Wgpu, "DirectX 12 (wgpu)"),
];

/// What a window that could not be opened at all needed.
#[cfg(not(windows))]
const NEEDS: &str = "FastTagger needs a desktop, and draws its window with OpenGL 2.0 or later. A remote desktop, or \
                     a virtual machine without a graphics driver, may not have it.";
#[cfg(windows)]
const NEEDS: &str = "FastTagger needs a desktop, and draws its window with OpenGL 2.0 or later, or else with DirectX \
                     12.";

fn options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    #[cfg_attr(not(windows), expect(unused_mut))]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FastTagger")
            .with_app_id("fasttagger")
            .with_icon(theme::app_icon())
            .with_inner_size(SIZE)
            .with_min_inner_size([900.0, 560.0]),
        renderer,
        ..eframe::NativeOptions::default()
    };
    // Where DirectX draws in software, the memory of its pictures is the computer's: it is asked to keep
    // little rather than to be fast.
    #[cfg(windows)]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        let device = std::sync::Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = std::sync::Arc::new(move |adapter| wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..device(adapter)
        });
    }
    options
}

/// Where FastTagger's state is.
fn data_dir(named: Option<PathBuf>) -> Result<PathBuf> {
    named.map_or_else(store::default_data_dir, Ok)
}

/// Answers what is asked without a window. The answer of a command is one line of JSON, also when it is
/// refused: then it is the error, and the exit status is 1.
fn without_a_window(asked: Asked) -> ExitCode {
    let failed = match asked {
        Asked::Help(text) => {
            say(&text);
            return ExitCode::SUCCESS;
        }
        Asked::Serve {
            folders,
            data_dir: named,
        } => match data_dir(named).and_then(|data_dir| agent::serve(&data_dir, &folders)) {
            Ok(()) => return ExitCode::SUCCESS,
            // The output is the protocol's.
            Err(e) => {
                complain(&e.to_string());
                return ExitCode::FAILURE;
            }
        },
        Asked::Operation {
            operation,
            given,
            data_dir: named,
        } => {
            let said = data_dir(named)
                .and_then(|data_dir| Agent::open(&data_dir, None, StagedBy::CommandLine))
                .and_then(|mut agent| agent.command(operation, given));
            match said {
                Ok(said) => {
                    say(&said.value.to_string());
                    for cut in said.cut {
                        complain(&format!("not all of a list: {cut}"));
                    }
                    return ExitCode::SUCCESS;
                }
                Err(e) => e,
            }
        }
    };
    say(&serde_json::json!(failed).to_string());
    ExitCode::FAILURE
}

/// Gives the window its MCP server, and says where it is.
#[cfg(feature = "ui-test")]
fn attach(ctx: &egui::Context, listener: fasttagger::mcp_http::Port) -> std::io::Result<()> {
    let address = listener.local_addr()?;
    fasttagger::window_mcp::attach(ctx, listener)?;
    say(&format!("The window's MCP server listens on http://{address}/mcp"));
    Ok(())
}

/// Runs the window without a display, until the process is ended.
#[cfg(feature = "ui-test")]
fn headless(config: AppConfig, listener: Option<fasttagger::mcp_http::Port>, running: Running) -> ExitCode {
    let config = AppConfig {
        // There is nobody to see a native dialog: nothing is chosen.
        pick_folder: Box::new(|_, done| done(Vec::new())),
        pick_file: Box::new(|_, done| done(None)),
        ..config
    };
    let ctx = egui::Context::default();
    let started = App::new(config, &ctx).map_err(|e| e.message).and_then(|app| {
        if let Some(listener) = listener {
            attach(&ctx, listener).map_err(|e| e.to_string())?;
        }
        Ok(app)
    });
    match started {
        Ok(mut app) => {
            fasttagger::headless::run(&ctx, &mut app, SIZE);
            drop(app);
            running.closed();
            ExitCode::SUCCESS
        }
        Err(message) => {
            let what = format!("The window could not be started: {message}");
            running.ended(&what);
            complain(&what);
            ExitCode::FAILURE
        }
    }
}

fn selftest(args: &cli::Args, data_dir: &Path) -> ExitCode {
    let report = engine::selftest(data_dir);
    let passed = report.passed();
    let json = serde_json::json!({ "passed": passed, "report": report });
    if args.json {
        say(&json.to_string());
    } else {
        say(&format!(
            "FastTagger {} self-test, metadata backend {} {} ({})",
            report.app_version, report.backend.name, report.backend.version, report.platform
        ));
        for check in &report.checks {
            let result = match check.result {
                engine::CheckResult::Pass => "PASS",
                engine::CheckResult::Fail => "FAIL",
                engine::CheckResult::NotRun => "NOT_RUN",
            };
            say(&format!("{result:<8} {:<20} {}", check.name, check.detail));
        }
        say(if passed { "SELFTEST PASS" } else { "SELFTEST FAIL" });
    }
    if let Some(file) = &args.report
        && let Err(e) = std::fs::write(file, format!("{json:#}\n"))
    {
        complain(&format!("the report could not be written to {}: {e}", file.display()));
        return ExitCode::FAILURE;
    }
    if passed { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
